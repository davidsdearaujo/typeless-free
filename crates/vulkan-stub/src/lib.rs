//! Stand-in for vulkan-1.dll on PCs without a GPU driver.
//!
//! The workers import a few Vulkan symbols, so Windows refuses to start them
//! when the DLL is missing. This one reports "no Vulkan here" for everything,
//! which ggml handles by using the CPU.
#![cfg(windows)]
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::ffi::{c_char, c_void};

const VK_ERROR_INCOMPATIBLE_DRIVER: i32 = -9;

/// On x64 the caller cleans the stack, so one function fits every signature.
extern "system" fn unavailable() -> i32 {
    VK_ERROR_INCOMPATIBLE_DRIVER
}

#[no_mangle]
pub extern "system" fn vkGetInstanceProcAddr(_: *mut c_void, _: *const c_char) -> *const c_void {
    unavailable as *const c_void
}

#[no_mangle]
pub extern "system" fn vkGetDeviceProcAddr(_: *mut c_void, _: *const c_char) -> *const c_void {
    unavailable as *const c_void
}

// Only reachable with a device, which can never exist here.
#[no_mangle]
pub extern "system" fn vkCmdCopyBuffer() {}
#[no_mangle]
pub extern "system" fn vkGetPhysicalDeviceFeatures2() {}
