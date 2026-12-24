//! The COM object around [`Effect`].
//!
//! The Windows audio engine creates effects as part of a larger COM object
//! ("aggregation"), which `#[implement]` cannot do. So this lays the object out by
//! hand: every interface forwards `IUnknown` calls to the outer object, and
//! only the identity interface in the first slot counts our own references.

use std::ffi::c_void;
use std::sync::atomic::{fence, AtomicU32, Ordering};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, E_POINTER, S_OK};
use windows::Win32::Media::Audio::Apo::*;
use windows_core::{
    ComObject, ComObjectInner, IUnknown, IUnknownImpl, IUnknown_Vtbl, Interface, GUID, HRESULT,
};

use crate::Effect;

#[repr(C)]
pub(crate) struct Object {
    identity: &'static IUnknown_Vtbl,
    apo: &'static IAudioProcessingObject_Vtbl,
    realtime: &'static IAudioProcessingObjectRT_Vtbl,
    configuration: &'static IAudioProcessingObjectConfiguration_Vtbl,
    effects: &'static IAudioSystemEffects2_Vtbl,
    references: AtomicU32,
    /// Not counted: the outer object owns this one. Points to `identity` when there is none.
    outer: *mut c_void,
    pub effect: Effect,
}

// The number is the distance back from the interface's slot to the start of `Object`.
static IDENTITY: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: identity_query,
    AddRef: identity_add_ref,
    Release: identity_release,
};
static APO: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl::new::<Object, -1>();
static REALTIME: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl::new::<Object, -2>();
static CONFIGURATION: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl::new::<Object, -3>();
static EFFECTS: IAudioSystemEffects2_Vtbl = IAudioSystemEffects2_Vtbl::new::<Object, -4>();

/// Creates the effect and returns its identity interface.
///
/// # Safety
/// `outer` must be null or an `IUnknown` that outlives the returned object.
pub(crate) unsafe fn create(effect: Effect, outer: *mut c_void) -> IUnknown {
    let object = Box::into_raw(Box::new(Object {
        identity: &IDENTITY,
        apo: &APO,
        realtime: &REALTIME,
        configuration: &CONFIGURATION,
        effects: &EFFECTS,
        references: AtomicU32::new(1),
        outer,
        effect,
    }));
    // SAFETY: `object` is live, starts with an IUnknown vtable, and its single
    // reference moves into the returned value.
    unsafe {
        if outer.is_null() {
            (*object).outer = object.cast();
        }
        IUnknown::from_raw(object.cast())
    }
}

unsafe extern "system" fn identity_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM passes our identity pointer, which is the start of an `Object`;
    // the slots below lie inside it. Each AddRef goes through the returned
    // interface, so it is counted by whoever will receive the Release.
    unsafe {
        let slot = match *iid {
            IUnknown::IID => 0,
            IAudioProcessingObject::IID => 1,
            IAudioProcessingObjectRT::IID => 2,
            IAudioProcessingObjectConfiguration::IID => 3,
            IAudioSystemEffects::IID | IAudioSystemEffects2::IID => 4,
            _ => {
                *out = std::ptr::null_mut();
                return E_NOINTERFACE;
            }
        };
        let interface = this.cast::<*mut c_void>().add(slot).cast::<c_void>();
        (vtable(interface).AddRef)(interface);
        *out = interface;
    }
    S_OK
}

unsafe extern "system" fn identity_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: as in `identity_query`.
    let object = unsafe { &*this.cast::<Object>() };
    object.references.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn identity_release(this: *mut c_void) -> u32 {
    let object = this.cast::<Object>();
    // SAFETY: as in `identity_query`; the box is freed once, by the last reference.
    unsafe {
        let left = (*object).references.fetch_sub(1, Ordering::Release) - 1;
        if left == 0 {
            fence(Ordering::Acquire);
            drop(Box::from_raw(object));
        }
        left
    }
}

/// # Safety
/// `interface` must be a live COM interface pointer.
unsafe fn vtable<'a>(interface: *mut c_void) -> &'a IUnknown_Vtbl {
    // SAFETY: every COM interface starts with a pointer to a table that starts with IUnknown's.
    unsafe { &**interface.cast::<*const IUnknown_Vtbl>() }
}

/// Used by every interface except the identity: all of it belongs to the outer object.
impl IUnknownImpl for Object {
    type Impl = Effect;

    fn get_impl(&self) -> &Effect {
        &self.effect
    }

    fn get_impl_mut(&mut self) -> &mut Effect {
        &mut self.effect
    }

    fn into_inner(self) -> Effect {
        self.effect
    }

    unsafe fn QueryInterface(&self, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the outer object outlives this one.
        unsafe { (vtable(self.outer).QueryInterface)(self.outer, iid, out) }
    }

    fn AddRef(&self) -> u32 {
        // SAFETY: as above.
        unsafe { (vtable(self.outer).AddRef)(self.outer) }
    }

    unsafe fn Release(this: *mut Self) -> u32 {
        // SAFETY: as above. `outer` is copied first, since this may free the object.
        unsafe {
            let outer = (*this).outer;
            (vtable(outer).Release)(outer)
        }
    }

    fn is_reference_count_one(&self) -> bool {
        self.references.load(Ordering::Acquire) == 1
    }

    unsafe fn GetTrustLevel(&self, _value: *mut i32) -> HRESULT {
        E_NOTIMPL
    }

    fn to_object(&self) -> ComObject<Effect>
    where
        Effect: ComObjectInner<Outer = Self>,
    {
        unreachable!("only for types made by #[implement]")
    }
}

// Needed only to satisfy the signature of `to_object`; nothing here calls either.
impl ComObjectInner for Effect {
    type Outer = Object;

    fn into_object(self) -> ComObject<Self> {
        unreachable!("use `create`")
    }
}
