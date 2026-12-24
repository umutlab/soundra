//! Feeds the microphone effect and the user's own speakers.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, sync_channel, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde::Serialize;
use soundra_shared::RING_RATE;

use crate::decode::Clip;
use crate::library::Settings;
use crate::link::Link;
use crate::mixer::{Bus, Command};

const TICK: Duration = Duration::from_millis(5);
/// Queued ahead of the effect; covers one 10 ms engine period plus timer jitter.
const LATENCY_MS: usize = 35;
/// Commands waiting for one output. Bounded, so audio callbacks never touch the allocator.
const QUEUE: usize = 256;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The effect has been loaded by Windows at least once.
    pub linked: bool,
    /// Some app is using the microphone right now.
    pub live: bool,
    pub mic_peak: f32,
    pub send_peak: f32,
    pub playing: Vec<Playing>,
    pub monitor_error: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Playing {
    pub sound: u64,
    pub progress: f32,
}

#[derive(Serialize)]
pub struct Output {
    pub id: String,
    pub name: String,
}

#[derive(Default)]
struct Levels {
    send: Arc<AtomicU32>,
    monitor: Arc<AtomicU32>,
    mic: AtomicU32,
    ducked: AtomicU32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Audience {
    Everyone,
    /// Preview: only the user hears it.
    OnlyMe,
}

enum MonitorEvent {
    Device(Option<String>),
    Failed(String),
    Quit,
}

pub struct Engine {
    levels: Arc<Levels>,
    status: Arc<Mutex<Status>>,
    send: SyncSender<Command>,
    monitor: SyncSender<Command>,
    /// Holds each playing sound until no output uses it, so that freeing its
    /// memory never happens inside an audio callback.
    in_use: Mutex<Vec<Arc<Clip>>>,
    monitor_events: Sender<MonitorEvent>,
    quit: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Engine {
    pub fn start(settings: &Settings) -> std::io::Result<Self> {
        let levels = Arc::new(Levels::default());
        let status = Arc::new(Mutex::new(Status::default()));
        let quit = Arc::new(AtomicBool::new(false));

        let (send, send_commands) = sync_channel(QUEUE);
        let feeder = {
            let bus = Bus::new(send_commands, levels.send.clone());
            let (levels, status, quit) = (levels.clone(), status.clone(), quit.clone());
            thread::Builder::new()
                .name("soundra-mic".into())
                .spawn(move || feed_microphone(bus, &levels, &status, &quit))?
        };

        let (monitor, monitor_commands) = sync_channel(QUEUE);
        let (monitor_events, events) = channel();
        let speaker = {
            let (status, failures) = (status.clone(), monitor_events.clone());
            let bus = Bus::new(monitor_commands, levels.monitor.clone());
            let bus = Arc::new(Mutex::new(bus));
            let mut device = settings.output_device.clone();
            thread::Builder::new()
                .name("soundra-monitor".into())
                .spawn(move || loop {
                    let opened = open_monitor(device.as_deref(), bus.clone(), failures.clone());
                    lock(&status).monitor_error = opened.as_ref().err().cloned();
                    let event = loop {
                        // Without a working device, look for one every few seconds.
                        let wait = match &opened {
                            Ok(monitor) if !monitor.missing => 86_400,
                            _ => 3,
                        };
                        match events.recv_timeout(Duration::from_secs(wait)) {
                            Err(RecvTimeoutError::Timeout) => match &opened {
                                Ok(_) if !is_connected(device.as_deref()) => {}
                                Ok(_) => break None,
                                Err(_) => {
                                    // Nobody heard these; do not play them late.
                                    lock(&bus).clear();
                                    break None;
                                }
                            },
                            Ok(event) => break Some(event),
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    };
                    drop(opened);
                    match event {
                        None => {}
                        Some(MonitorEvent::Device(new)) => device = new,
                        Some(MonitorEvent::Quit) => return,
                        Some(MonitorEvent::Failed(error)) => {
                            lock(&status).monitor_error = Some(error);
                            thread::sleep(Duration::from_millis(500));
                            // One fault can report many errors; reopen only once.
                            while let Ok(event) = events.try_recv() {
                                match event {
                                    MonitorEvent::Device(new) => device = new,
                                    MonitorEvent::Failed(_) => {}
                                    MonitorEvent::Quit => return,
                                }
                            }
                        }
                    }
                })?
        };

        let engine = Self {
            levels,
            status,
            send,
            monitor,
            in_use: Mutex::default(),
            monitor_events,
            quit,
            threads: vec![feeder, speaker],
        };
        engine.set_levels(settings);
        Ok(engine)
    }

    pub fn set_levels(&self, s: &Settings) {
        let store = |to: &AtomicU32, value: f32| to.store(value.to_bits(), Ordering::Relaxed);
        store(&self.levels.send, s.send_volume);
        store(&self.levels.monitor, s.monitor_volume);
        store(&self.levels.mic, s.mic_volume);
        let ducked = if s.duck { s.duck_level } else { 1.0 };
        store(&self.levels.ducked, s.mic_volume * ducked);
    }

    pub fn set_output(&self, device: Option<String>) {
        let _ = self.monitor_events.send(MonitorEvent::Device(device));
    }

    fn broadcast(&self, command: impl Fn() -> Command) {
        let _ = self.send.try_send(command());
        let _ = self.monitor.try_send(command());
    }

    pub fn play(&self, sound: u64, clip: &Arc<Clip>, gain: f32, audience: Audience) {
        lock(&self.in_use).push(clip.clone());
        let play = || Command::Play {
            sound,
            clip: clip.clone(),
            gain,
        };
        match audience {
            Audience::Everyone => self.broadcast(play),
            Audience::OnlyMe => {
                let _ = self.monitor.try_send(play());
            }
        }
    }

    pub fn set_gain(&self, sound: u64, gain: f32) {
        self.broadcast(|| Command::SetGain { sound, gain });
    }

    pub fn stop(&self, sound: u64) {
        self.broadcast(|| Command::Stop { sound });
    }

    pub fn stop_all(&self) {
        self.broadcast(|| Command::StopAll);
    }

    pub fn status(&self) -> Status {
        lock(&self.in_use).retain(|clip| Arc::strong_count(clip) > 1);
        lock(&self.status).clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        let _ = self.monitor_events.send(MonitorEvent::Quit);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn feed_microphone(mut bus: Bus, levels: &Levels, status: &Mutex<Status>, quit: &AtomicBool) {
    let mut link: Option<Link> = None;
    let mut last_attempt: Option<Instant> = None;
    let mut last_beat = 0;
    let mut last_beat_at: Option<Instant> = None;
    let mut last_tick = Instant::now();
    let mut idle_debt = 0.0f64;
    let mut block: Vec<[f32; 2]> = Vec::new();

    while !quit.load(Ordering::Relaxed) {
        thread::sleep(TICK);
        let now = Instant::now();
        let elapsed = now - last_tick;
        last_tick = now;

        if link.is_none() && last_attempt.is_none_or(|t| now - t > Duration::from_secs(1)) {
            last_attempt = Some(now);
            link = Link::open();
            if let Some(link) = &link {
                link.shared().clear_pending();
            }
            last_beat = link
                .as_ref()
                .map_or(0, |l| l.shared().effect_beat.load(Ordering::Relaxed));
        }

        let mut live = false;
        let (mut mic_peak, mut send_peak) = (0.0, 0.0);
        if let Some(link) = &link {
            let shared = link.shared();
            let beat = shared.effect_beat.load(Ordering::Relaxed);
            if beat != last_beat {
                last_beat = beat;
                last_beat_at = Some(now);
            }
            live = last_beat_at.is_some_and(|t| now - t < Duration::from_millis(250));
            let level = if bus.is_playing() {
                &levels.ducked
            } else {
                &levels.mic
            };
            shared
                .mic_gain
                .store(level.load(Ordering::Relaxed), Ordering::Relaxed);
            shared.app_beat.fetch_add(1, Ordering::Relaxed);
            if live {
                let latency = RING_RATE as usize * LATENCY_MS / 1000;
                block.resize(shared.wanted(latency), [0.0; 2]);
                bus.render(&mut block, RING_RATE);
                shared.push(&block);
                let peak = |bits: &AtomicU32| {
                    let v = f32::from_bits(bits.load(Ordering::Relaxed));
                    if v.is_finite() {
                        v.clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                };
                mic_peak = peak(&shared.mic_peak);
                send_peak = peak(&shared.out_peak);
            }
        }
        if !live {
            // Nobody is listening: keep time so progress and endings stay correct.
            idle_debt += elapsed.as_secs_f64().min(0.5) * f64::from(RING_RATE);
            block.resize(idle_debt as usize, [0.0; 2]);
            idle_debt = idle_debt.fract();
            bus.render(&mut block, RING_RATE);
        }

        let mut status = lock(status);
        status.linked = link.is_some();
        status.live = live;
        status.mic_peak = mic_peak;
        status.send_peak = send_peak;
        status.playing.clear();
        status.playing.extend(
            bus.progress()
                .map(|(sound, progress)| Playing { sound, progress }),
        );
    }
}

struct Monitor {
    _stream: cpal::Stream,
    /// The chosen device is unplugged, so the default one is used for now.
    missing: bool,
}

fn open_monitor(
    id: Option<&str>,
    bus: Arc<Mutex<Bus>>,
    failures: Sender<MonitorEvent>,
) -> Result<Monitor, String> {
    let host = cpal::default_host();
    // Searches the connected devices only; an unplugged one can still be looked up by id.
    let chosen = id.and_then(|id| host.output_devices().ok()?.find(|d| has_id(d, id)));
    let missing = id.is_some() && chosen.is_none();
    let device = chosen
        .or_else(|| host.default_output_device())
        .ok_or("Ses çıkış aygıtı bulunamadı.")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    if config.sample_format() != cpal::SampleFormat::F32 {
        return Err("Bu çıkış aygıtının ses biçimi desteklenmiyor.".into());
    }
    let config: cpal::StreamConfig = config.into();
    let (channels, rate) = (config.channels as usize, config.sample_rate);
    let mut block = vec![[0.0f32; 2]; 4096];
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                // Never contended: the previous stream is closed before a new one opens.
                let mut bus = lock(&bus);
                for part in out.chunks_mut(4096 * channels) {
                    let block = &mut block[..part.len() / channels];
                    bus.render(block, rate);
                    for (frame, sample) in part.chunks_exact_mut(channels).zip(block) {
                        match frame {
                            [mono] => *mono = (sample[0] + sample[1]) * 0.5,
                            [left, right, ..] => (*left, *right) = (sample[0], sample[1]),
                            [] => {}
                        }
                    }
                }
            },
            move |error| {
                let _ = failures.send(MonitorEvent::Failed(error.to_string()));
            },
            Some(Duration::from_secs(3)),
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Monitor {
        _stream: stream,
        missing,
    })
}

fn has_id(device: &cpal::Device, id: &str) -> bool {
    device.id().is_ok_and(|found| found.to_string() == id)
}

fn is_connected(id: Option<&str>) -> bool {
    id.is_some_and(|id| {
        cpal::default_host()
            .output_devices()
            .is_ok_and(|mut devices| devices.any(|d| has_id(&d, id)))
    })
}

pub fn outputs() -> Vec<Output> {
    let Ok(devices) = cpal::default_host().output_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|d| {
            Some(Output {
                id: d.id().ok()?.to_string(),
                name: d.description().ok()?.name().to_owned(),
            })
        })
        .collect()
}

/// A microphone; `id` is the endpoint GUID, e.g. `{db3d…}`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub fn microphones() -> Vec<Microphone> {
    let host = cpal::default_host();
    let guid = |d: &cpal::Device| {
        let id = d.id().ok()?.to_string();
        id.rfind('{').map(|at| id[at..].to_owned())
    };
    let default = host.default_input_device().and_then(|d| guid(&d));
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|d| {
            let id = guid(&d)?;
            Some(Microphone {
                is_default: default.as_ref() == Some(&id),
                name: d.description().ok()?.name().to_owned(),
                id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_progress_and_finish_without_the_effect() {
        let settings = Settings {
            monitor_volume: 0.0,
            ..Settings::default()
        };
        let engine = Engine::start(&settings).unwrap();
        let clip = Arc::new(Clip {
            frames: vec![[0.1; 2]; 14_400],
            rate: 48_000,
        });
        engine.play(7, &clip, 1.0, Audience::Everyone);
        thread::sleep(Duration::from_millis(120));
        let status = engine.status();
        assert_eq!(status.playing.len(), 1);
        assert_eq!(status.playing[0].sound, 7);
        assert!(status.playing[0].progress > 0.1);
        thread::sleep(Duration::from_millis(500));
        assert!(engine.status().playing.is_empty());

        assert!(
            microphones().iter().all(|m| m.id.len() == 38),
            "GUID with braces"
        );

        engine.play(8, &clip, 1.0, Audience::OnlyMe);
        thread::sleep(Duration::from_millis(60));
        assert!(
            engine.status().playing.is_empty(),
            "previews never reach the microphone"
        );
    }
}
