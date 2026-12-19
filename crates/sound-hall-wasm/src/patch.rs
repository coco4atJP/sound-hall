//! Parameter discovery and atomic live patching for JS hosts.
use super::WasmStudio;
use sound_hall_core::{
    bank_presets, session::patch_json, synth::design::edit_patch, PresetMetadata, SoundHallEngine,
};

pub(super) fn install(
    engine: &mut SoundHallEngine,
    patches: &[Option<PresetMetadata>; 16],
) -> Result<(), String> {
    for (ch, preset) in patches.iter().enumerate() {
        if let Some(preset) = preset {
            engine.set_patch(ch as u8, *preset)?;
        }
    }
    Ok(())
}

// Build a copy before touching the engine. A caller can inspect a candidate
// (including parameters exposed by changing oscillator types) or commit it.
unsafe fn candidate(
    bank: u8,
    program: u8,
    edits: *const u8,
    len: usize,
) -> Result<PresetMetadata, String> {
    let mut patch = bank_presets(bank)
        .get(program as usize)
        .copied()
        .ok_or_else(|| format!("unknown preset {bank}:{program}"))?;
    if len == 0 {
        return Ok(patch);
    }
    if edits.is_null() || len > 16384 {
        return Err("invalid patch buffer (maximum 16 KiB)".into());
    }
    let bytes = std::slice::from_raw_parts(edits, len);
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    for assignment in text.split_ascii_whitespace() {
        let (key, raw) = assignment
            .split_once('=')
            .ok_or_else(|| format!("expected key=value, got {assignment}"))?;
        let value = raw
            .parse::<f32>()
            .map_err(|_| format!("invalid value for {key}"))?;
        edit_patch(&mut patch, key, value)?;
    }
    Ok(patch)
}

/// Prepare UTF-8 JSON instrument metadata and parameter ranges after applying
/// optional `key=value` assignments. Returns the length in bytes or zero on failure.
///
/// # Safety
/// `ptr` must be a valid pointer from `sh_engine_new`. When `len` is nonzero,
/// `edits` must point to `len` readable bytes outside the studio allocation.
#[no_mangle]
pub unsafe extern "C" fn sh_patch_info(
    ptr: *mut WasmStudio,
    bank: u8,
    program: u8,
    edits: *const u8,
    len: usize,
) -> usize {
    let Some(studio) = ptr.as_mut() else {
        return 0;
    };
    match candidate(bank, program, edits, len) {
        Ok(preset) => {
            studio.patch_info = patch_json(&preset).into_bytes();
            studio.last_error.clear();
            studio.patch_info.len()
        }
        Err(err) => {
            studio.patch_info.clear();
            studio.last_error = err.into_bytes();
            0
        }
    }
}

/// Read the result of `sh_patch_info`, valid until the next call or engine disposal.
///
/// # Safety
/// `ptr` must be a valid pointer from `sh_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn sh_patch_info_ptr(ptr: *const WasmStudio) -> *const u8 {
    ptr.as_ref()
        .map(|studio| studio.patch_info.as_ptr())
        .unwrap_or(core::ptr::null())
}

/// Select a preset and edit its parameters with space-separated `key=value`
/// assignments. Affects subsequent live notes only. Returns 1 for success,
/// 0 for errors. The loaded score and offline export remain unchanged.
///
/// # Safety
/// `ptr` must be a valid pointer from `sh_engine_new`. When `len` is nonzero,
/// `edits` must point to `len` readable bytes outside the studio allocation.
#[no_mangle]
pub unsafe extern "C" fn sh_set_patch(
    ptr: *mut WasmStudio,
    channel: u8,
    bank: u8,
    program: u8,
    edits: *const u8,
    len: usize,
) -> u32 {
    let Some(studio) = ptr.as_mut() else {
        return 0;
    };
    let result = candidate(bank, program, edits, len)
        .and_then(|patch| studio.engine.set_patch(channel, patch));
    match result {
        Ok(()) => {
            studio.channel_banks[channel as usize] = bank;
            studio.channel_programs[channel as usize] = program;
            studio.last_error.clear();
            1
        }
        Err(err) => {
            studio.last_error = err.into_bytes();
            0
        }
    }
}
