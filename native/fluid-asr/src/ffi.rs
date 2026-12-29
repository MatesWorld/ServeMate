//! Raw C ABI of the FluidAudio Swift shim
//! (`../swift/fluidaudio-shim`, linked statically by build.rs).
//!
//! Every returned `*mut c_char` is a malloc'd JSON string that must be
//! released with `tm_asr_free_string`. Calls block until complete; the shim
//! serializes runtime access internally. Cancellation, string disposal,
//! installed-file checks and preloads stay callable while another call is in
//! flight.

use std::os::raw::{c_char, c_void};

extern "C" {
    pub fn tm_asr_set_models_dir(path: *const c_char);
    pub fn tm_asr_set_speech_model(id: *const c_char);
    pub fn tm_asr_model_installed(id: *const c_char) -> bool;
    pub fn tm_asr_delete_model(model_id: *const c_char) -> *mut c_char;
    pub fn tm_asr_preload_model(model_id: *const c_char) -> *mut c_char;
    pub fn tm_asr_prepare() -> *mut c_char;
    pub fn tm_asr_transcribe(
        samples: *const f32,
        len: usize,
        keep_start: f64,
        keep_end: f64,
        is_cancelled: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
        ctx: *mut c_void,
    ) -> *mut c_char;
    pub fn tm_asr_cancel();
    pub fn tm_asr_keep_warm(folder: *const c_char);
    pub fn tm_asr_unload();
    pub fn tm_asr_free_string(ptr: *mut c_char);
}
