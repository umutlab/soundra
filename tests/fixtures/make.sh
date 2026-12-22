#!/bin/sh
# Regenerates the one second 440 Hz test tones (needs ffmpeg).
cd "$(dirname "$0")" || exit 1
for f in mp3 ogg flac m4a aac aiff caf mka; do
    case $f in
        ogg | mka) codec="-c:a libvorbis" ;;
        caf) codec="-c:a pcm_s16le" ;;
        *) codec="" ;;
    esac
    ffmpeg -v error -y -f lavfi -i "aevalsrc=0.5*sin(2*PI*440*t):s=44100:d=1" $codec "tone.$f"
done
