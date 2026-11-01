//! `IPolicyConfig`, the undocumented interface the Sound control panel sets default endpoints
//! with. No Windows SDK header declares it; the GUIDs and the method order are those of the
//! MIT-licensed AudioDeviceCmdlets (github.com/frgnca/AudioDeviceCmdlets, `IPolicyConfig.cs` and
//! `PolicyConfigClient.cs`). Only `SetDefaultEndpoint` is called, so the ten methods before it
//! are kept as untyped vtable slots.

use std::ffi::c_void;

use windows::Win32::Media::Audio::ERole;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR};

/// `CPolicyConfigClient`, the class that implements [`IPolicyConfig`].
pub(super) const CLSID_POLICY_CONFIG: GUID =
    GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[repr(transparent)]
#[derive(Clone)]
pub(super) struct IPolicyConfig(IUnknown);

// SAFETY: IPolicyConfig derives from IUnknown, `IID` is its interface id and `Vtable` matches its
// method order up to `SetDefaultEndpoint`, the last slot this crate reads.
unsafe impl Interface for IPolicyConfig {
    type Vtable = Vtable;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

#[repr(C)]
pub(super) struct Vtable {
    base: IUnknown_Vtbl,
    /// `GetMixFormat`, `GetDeviceFormat`, `ResetDeviceFormat`, `SetDeviceFormat`,
    /// `GetProcessingPeriod`, `SetProcessingPeriod`, `GetShareMode`, `SetShareMode`,
    /// `GetPropertyValue` and `SetPropertyValue`, in that order; never called.
    _unused: [*const c_void; 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
}

impl IPolicyConfig {
    /// Makes the endpoint `id` the default for `role`.
    ///
    /// # Safety
    ///
    /// `id` points to a NUL-terminated UTF-16 string that outlives the call.
    pub(super) unsafe fn set_default_endpoint(
        &self,
        id: PCWSTR,
        role: ERole,
    ) -> windows::core::Result<()> {
        // SAFETY: the object is alive, its vtable has this slot, and the caller vouches for `id`.
        unsafe { (self.vtable().set_default_endpoint)(self.as_raw(), id, role) }.ok()
    }
}
