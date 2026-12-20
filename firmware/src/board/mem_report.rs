//! Internal RAM budget: free heap per boot stage and the stack headroom of
//! every task. Internal RAM is what runs out on this board (bead
//! ai-bitwarden-hw-key-qqo.45), so both are logged on every boot.

use std::ffi::CStr;
use std::sync::{Mutex, PoisonError};

use esp_idf_svc::sys;

/// ESP-IDF's own tasks, found by name.
const SYSTEM_TASKS: &[&CStr] = &[
    c"main",
    c"bhk_tud",
    c"nimble_host",
    c"btController",
    c"esp_timer",
    c"ipc0",
    c"ipc1",
    c"IDLE0",
    c"IDLE1",
    c"Tmr Svc",
];

/// Rust threads, which FreeRTOS only knows as `pthread`.
static THREADS: Mutex<Vec<(&str, usize)>> = Mutex::new(Vec::new());

/// Call first thing in a thread that never exits before [`stacks`] runs.
pub fn register_thread(name: &'static str) {
    // SAFETY: no preconditions.
    let task = unsafe { sys::xTaskGetCurrentTaskHandle() } as usize;
    THREADS.lock().unwrap_or_else(PoisonError::into_inner).push((name, task));
}

/// Logs the internal heap after the boot stage `stage`.
pub fn stage(stage: &str) {
    // SAFETY: plain heap queries, no preconditions.
    let (free, largest, lowest) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_INTERNAL),
            sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_INTERNAL),
        )
    };
    log::info!("mem: {stage}: internal free={free} largest={largest} lowest={lowest}");
}

/// Logs the unused stack bytes of each task that exists.
pub fn stacks() {
    for name in SYSTEM_TASKS {
        // SAFETY: `name` is NUL-terminated; none of these tasks is deleted
        // while this runs (`bhk_tud` only goes away just before a restart).
        let task = unsafe { sys::xTaskGetHandle(name.as_ptr()) };
        if !task.is_null() {
            stack(&name.to_string_lossy(), task);
        }
    }
    for &(name, task) in THREADS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        stack(name, task as sys::TaskHandle_t);
    }
}

fn stack(name: &str, task: sys::TaskHandle_t) {
    // SAFETY: `task` is a live task, see the callers.
    let unused = unsafe { sys::uxTaskGetStackHighWaterMark(task) };
    log::info!("mem: stack {name}: unused={unused}");
}
