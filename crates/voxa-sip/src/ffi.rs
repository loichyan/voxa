use std::ffi::{CStr, CString, c_char, c_int, c_void};

pub(crate) const VOXA_EV_REG_STATE: c_int = 1;
pub(crate) const VOXA_EV_INCOMING_CALL: c_int = 2;
pub(crate) const VOXA_EV_CALL_STATE: c_int = 3;
pub(crate) const VOXA_EV_CALL_ENDED: c_int = 4;
pub(crate) const VOXA_EV_BUSY_REJECTED: c_int = 5;
pub(crate) const VOXA_EV_MESSAGE_RECEIVED: c_int = 6;
pub(crate) const VOXA_EV_MESSAGE_STATUS: c_int = 7;
pub(crate) const VOXA_EV_ERROR: c_int = 8;

pub(crate) const VOXA_REG_DISABLED: c_int = 0;
pub(crate) const VOXA_REG_REGISTERING: c_int = 1;
pub(crate) const VOXA_REG_REGISTERED: c_int = 2;
pub(crate) const VOXA_REG_FAILED: c_int = 3;

pub(crate) const VOXA_CALL_IDLE: c_int = 0;
pub(crate) const VOXA_CALL_DIALING: c_int = 1;
pub(crate) const VOXA_CALL_RINGING: c_int = 2;
pub(crate) const VOXA_CALL_CONFIRMED: c_int = 3;

pub(crate) const VOXA_SLOT_LOCAL: c_int = 0;
pub(crate) const VOXA_SLOT_REMOTE: c_int = 1;

pub(crate) const VOXA_TRANSPORT_AUTO: c_int = 0;
pub(crate) const VOXA_TRANSPORT_UDP: c_int = 1;
pub(crate) const VOXA_TRANSPORT_TCP: c_int = 2;

#[repr(C)]
pub(crate) struct VoxaShim {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct VoxaShimConfig {
    pub display_name: *const c_char,
    pub bind_port: u16,
    pub transport_mode: c_int,
    pub is_registrar: c_int,
    pub domain: *const c_char,
    pub username: *const c_char,
    pub password: *const c_char,
    pub null_audio: c_int,
    pub colorbar_video: c_int,
    pub video_enabled: c_int,
    pub ice_enabled: c_int,
    pub stun_server: *const c_char,
}

pub(crate) type VoxaEventCb = unsafe extern "C" fn(
    user_data: *mut c_void,
    event_kind: c_int,
    code: c_int,
    flag_a: c_int,
    flag_b: c_int,
    peer_or_target: *const c_char,
    text: *const c_char,
);

pub(crate) type VoxaFrameCb = unsafe extern "C" fn(
    user_data: *mut c_void,
    slot_kind: c_int,
    width: u32,
    height: u32,
    y_plane: *const u8,
    u_plane: *const u8,
    v_plane: *const u8,
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
);

unsafe extern "C" {
    pub(crate) fn voxa_shim_init(
        cfg: *const VoxaShimConfig,
        on_event: VoxaEventCb,
        on_frame: VoxaFrameCb,
        user_data: *mut c_void,
        out_shim: *mut *mut VoxaShim,
        out_local_uri: *mut c_char,
        local_uri_cap: usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_shutdown(shim: *mut VoxaShim);

    pub(crate) fn voxa_shim_dial(
        shim: *mut VoxaShim,
        target_uri: *const c_char,
        with_video: c_int,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_accept(
        shim: *mut VoxaShim,
        with_video: c_int,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_hangup_or_reject(
        shim: *mut VoxaShim,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_set_mic_muted(
        shim: *mut VoxaShim,
        muted: c_int,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_set_camera_enabled(
        shim: *mut VoxaShim,
        enabled: c_int,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_send_message(
        shim: *mut VoxaShim,
        target_uri: *const c_char,
        markdown: *const c_char,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    pub(crate) fn voxa_shim_poll(shim: *mut VoxaShim, timeout_ms: c_int) -> c_int;
}

pub(crate) fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Callback pointers are NUL-terminated C strings owned by PJSIP for the
    // duration of the callback.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn c_buf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&byte| byte != 0)
        .map(|&byte| byte as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(crate) fn to_cstring(field: &str, value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| format!("{field} contains an interior NUL byte"))
}
