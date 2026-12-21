//! macOS 14.2+ per-process CoreAudio tap (`AudioHardwareCreateProcessTap`).
//! Zero injection and zero virtual audio driver required; gated by macOS
//! System Audio Recording TCC when capturing rendered audio from another PID.
#![allow(unsafe_code)]

use farsite_game_adapter::AudioCapture;
use farsite_game_proto::{AudioSnapshot, DiagnosticCode, GameDiagnostic, encode_wav_pcm16};
use std::ffi::{c_char, c_void};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type AudioObjectID = u32;
type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type AudioDeviceIOProcID = *mut c_void;

const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
const K_AUDIO_HARDWARE_PROP_TRANSLATE_PID: u32 = u32::from_be_bytes(*b"id2p");
const K_AUDIO_TAP_PROP_UID: u32 = u32::from_be_bytes(*b"tuid");
const K_AUDIO_TAP_PROP_FORMAT: u32 = u32::from_be_bytes(*b"tfmt");
const K_AUDIO_OBJECT_PROP_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROP_ELEMENT_MAIN: u32 = 0;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

type AudioDeviceIOProc = unsafe extern "C" fn(
    device: AudioObjectID,
    now: *const c_void,
    input_data: *const AudioBufferList,
    input_time: *const c_void,
    output_data: *mut AudioBufferList,
    output_time: *const c_void,
    client_data: *mut c_void,
) -> OSStatus;

type CreateProcessTapFn =
    unsafe extern "C" fn(description: *mut c_void, out_tap_id: *mut AudioObjectID) -> OSStatus;
type DestroyProcessTapFn = unsafe extern "C" fn(tap_id: AudioObjectID) -> OSStatus;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;
    fn AudioHardwareCreateAggregateDevice(
        description: CFDictionaryRef,
        out_device_id: *mut AudioObjectID,
    ) -> OSStatus;
    fn AudioHardwareDestroyAggregateDevice(device_id: AudioObjectID) -> OSStatus;
    fn AudioDeviceCreateIOProcID(
        device: AudioObjectID,
        proc_fn: AudioDeviceIOProc,
        client_data: *mut c_void,
        out_io_proc_id: *mut AudioDeviceIOProcID,
    ) -> OSStatus;
    fn AudioDeviceDestroyIOProcID(device: AudioObjectID, io_proc_id: AudioDeviceIOProcID)
        -> OSStatus;
    fn AudioDeviceStart(device: AudioObjectID, io_proc_id: AudioDeviceIOProcID) -> OSStatus;
    fn AudioDeviceStop(device: AudioObjectID, io_proc_id: AudioDeviceIOProcID) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFTypeArrayCallBacks: c_void;
    fn CFRelease(cf: CFTypeRef);
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        is_external: u8,
    ) -> CFStringRef;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_cbs: *const c_void,
        val_cbs: *const c_void,
    ) -> CFDictionaryRef;
    fn CFArrayCreate(
        alloc: *const c_void,
        values: *const *const c_void,
        num_values: isize,
        cbs: *const c_void,
    ) -> CFArrayRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

unsafe fn cf_str(s: &str) -> CFStringRef {
    unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    }
}

unsafe extern "C" fn tap_io_proc(
    _device: AudioObjectID,
    _now: *const c_void,
    input_data: *const AudioBufferList,
    _input_time: *const c_void,
    _output_data: *mut AudioBufferList,
    _output_time: *const c_void,
    client_data: *mut c_void,
) -> OSStatus {
    if input_data.is_null() || client_data.is_null() {
        return 0;
    }
    let state = unsafe { &*(client_data as *const Arc<Mutex<Vec<f32>>>) };
    if let Ok(mut buf) = state.try_lock() {
        let abl = unsafe { &*input_data };
        let count = abl.number_buffers.min(4) as usize;
        let first = abl.buffers.as_ptr();
        for i in 0..count {
            let ab = unsafe { &*first.add(i) };
            if !ab.data.is_null() && ab.data_byte_size >= 4 && buf.len() < 48_000 * 2 * 10 {
                let n = (ab.data_byte_size as usize) / 4;
                let floats = unsafe { std::slice::from_raw_parts(ab.data as *const f32, n) };
                buf.extend_from_slice(floats);
            }
        }
    }
    0
}

pub fn capture_process_audio(pid: u32, duration_ms: u64) -> Result<AudioCapture, GameDiagnostic> {
    unsafe {
        let create_sym = dlsym(RTLD_DEFAULT, c"AudioHardwareCreateProcessTap".as_ptr());
        let destroy_sym = dlsym(RTLD_DEFAULT, c"AudioHardwareDestroyProcessTap".as_ptr());
        if create_sym.is_null() || destroy_sym.is_null() {
            return Err(diag(
                DiagnosticCode::Unsupported,
                "CoreAudio AudioHardwareCreateProcessTap requires macOS 14.2+",
            ));
        }
        let create_tap: CreateProcessTapFn = std::mem::transmute(create_sym);
        let destroy_tap: DestroyProcessTapFn = std::mem::transmute(destroy_sym);

        // Translate target PID to CoreAudio AudioObjectID.
        let pid_i32 = pid as i32;
        let mut proc_obj: AudioObjectID = 0;
        let mut size = std::mem::size_of::<AudioObjectID>() as u32;
        let addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_HARDWARE_PROP_TRANSLATE_PID,
            scope: K_AUDIO_OBJECT_PROP_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let st = AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            std::mem::size_of::<i32>() as u32,
            (&pid_i32 as *const i32).cast(),
            &mut size,
            (&mut proc_obj as *mut AudioObjectID).cast(),
        );
        if st != 0 || proc_obj == 0 {
            return Err(diag(
                DiagnosticCode::EngineError,
                format!("PID {pid} has no active CoreAudio process object (status={st})"),
            ));
        }

        // Build NSArray<NSNumber*> containing [proc_obj] and CATapDescription.
        let ns_number_cls = objc_getClass(c"NSNumber".as_ptr());
        let ns_array_cls = objc_getClass(c"NSArray".as_ptr());
        let tap_desc_cls = objc_getClass(c"CATapDescription".as_ptr());
        if ns_number_cls.is_null() || ns_array_cls.is_null() || tap_desc_cls.is_null() {
            return Err(diag(
                DiagnosticCode::Unsupported,
                "CATapDescription Objective-C class unavailable on this macOS version",
            ));
        }
        let msg_u32: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_0: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_void: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());

        let num = msg_u32(
            ns_number_cls,
            sel_registerName(c"numberWithUnsignedInt:".as_ptr()),
            proc_obj,
        );
        let arr = msg_ptr(
            ns_array_cls,
            sel_registerName(c"arrayWithObject:".as_ptr()),
            num,
        );
        let desc_alloc = msg_0(tap_desc_cls, sel_registerName(c"alloc".as_ptr()));
        let desc = msg_ptr(
            desc_alloc,
            sel_registerName(c"initStereoMixdownOfProcesses:".as_ptr()),
            arr,
        );
        if desc.is_null() {
            return Err(diag(
                DiagnosticCode::EngineError,
                "failed to initialize CATapDescription for target PID",
            ));
        }

        let mut tap_id: AudioObjectID = 0;
        let tap_st = create_tap(desc, &mut tap_id);
        msg_void(desc, sel_registerName(c"release".as_ptr()));
        if tap_st != 0 || tap_id == 0 {
            return Err(diag(
                DiagnosticCode::EngineError,
                format!("AudioHardwareCreateProcessTap failed (OSStatus={tap_st}); verify System Audio Recording permission via `farsite-game doctor`"),
            ));
        }

        // Read tap UID & ASBD format.
        let mut tap_uid: CFStringRef = std::ptr::null();
        let mut uid_size = std::mem::size_of::<CFStringRef>() as u32;
        let uid_addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_TAP_PROP_UID,
            scope: K_AUDIO_OBJECT_PROP_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let uid_st = AudioObjectGetPropertyData(
            tap_id,
            &uid_addr,
            0,
            std::ptr::null(),
            &mut uid_size,
            (&mut tap_uid as *mut CFStringRef).cast(),
        );
        let mut asbd = AudioStreamBasicDescription::default();
        let mut fmt_size = std::mem::size_of::<AudioStreamBasicDescription>() as u32;
        let fmt_addr = AudioObjectPropertyAddress {
            selector: K_AUDIO_TAP_PROP_FORMAT,
            scope: K_AUDIO_OBJECT_PROP_SCOPE_GLOBAL,
            element: K_AUDIO_OBJECT_PROP_ELEMENT_MAIN,
        };
        let _ = AudioObjectGetPropertyData(
            tap_id,
            &fmt_addr,
            0,
            std::ptr::null(),
            &mut fmt_size,
            (&mut asbd as *mut AudioStreamBasicDescription).cast(),
        );
        if uid_st != 0 || tap_uid.is_null() {
            let _ = destroy_tap(tap_id);
            return Err(diag(
                DiagnosticCode::EngineError,
                format!("failed to read CoreAudio tap UID (OSStatus={uid_st})"),
            ));
        }

        // Create a private aggregate device attached to the process tap.
        let k_name = cf_str("name");
        let v_name = cf_str("farsite-game-tap");
        let k_uid = cf_str("uid");
        let v_uid = cf_str(&format!("com.farsite.tap.{pid}.{}", std::process::id()));
        let k_priv = cf_str("private");
        let k_tap_list = cf_str("taps");
        let k_sub_uid = cf_str("uid");
        let tap_entry_keys = [k_sub_uid];
        let tap_entry_vals = [tap_uid];
        let tap_entry = CFDictionaryCreate(
            std::ptr::null(),
            tap_entry_keys.as_ptr().cast(),
            tap_entry_vals.as_ptr().cast(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let taps_vals = [tap_entry];
        let taps_arr: CFArrayRef = CFArrayCreate(
            std::ptr::null(),
            taps_vals.as_ptr().cast(),
            1,
            &kCFTypeArrayCallBacks,
        );
        let agg_keys = [k_name, k_uid, k_priv, k_tap_list];
        let agg_vals = [v_name, v_uid, kCFBooleanTrue, taps_arr];
        let agg_desc = CFDictionaryCreate(
            std::ptr::null(),
            agg_keys.as_ptr().cast(),
            agg_vals.as_ptr().cast(),
            4,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );

        let mut agg_dev: AudioObjectID = 0;
        let agg_st = AudioHardwareCreateAggregateDevice(agg_desc, &mut agg_dev);
        CFRelease(agg_desc);
        CFRelease(taps_arr);
        CFRelease(tap_entry);
        CFRelease(tap_uid);
        CFRelease(k_name);
        CFRelease(v_name);
        CFRelease(k_uid);
        CFRelease(v_uid);
        CFRelease(k_priv);
        CFRelease(k_tap_list);
        CFRelease(k_sub_uid);

        if agg_st != 0 || agg_dev == 0 {
            let _ = destroy_tap(tap_id);
            return Err(diag(
                DiagnosticCode::EngineError,
                format!("AudioHardwareCreateAggregateDevice failed (OSStatus={agg_st})"),
            ));
        }

        let captured = Arc::new(Mutex::new(Vec::<f32>::new()));
        let ctx_box = Box::new(Arc::clone(&captured));
        let ctx_ptr = Box::into_raw(ctx_box);
        let mut io_proc_id: AudioDeviceIOProcID = std::ptr::null_mut();
        let proc_st =
            AudioDeviceCreateIOProcID(agg_dev, tap_io_proc, ctx_ptr.cast(), &mut io_proc_id);
        if proc_st == 0 && !io_proc_id.is_null() {
            let start_st = AudioDeviceStart(agg_dev, io_proc_id);
            if start_st == 0 {
                std::thread::sleep(Duration::from_millis(duration_ms));
                let _ = AudioDeviceStop(agg_dev, io_proc_id);
            }
            let _ = AudioDeviceDestroyIOProcID(agg_dev, io_proc_id);
        }
        let _ = AudioHardwareDestroyAggregateDevice(agg_dev);
        let _ = destroy_tap(tap_id);
        drop(Box::from_raw(ctx_ptr));

        let samples = captured.lock().map(|g| g.clone()).unwrap_or_default();
        let sample_rate = if asbd.sample_rate > 1000.0 {
            asbd.sample_rate.round() as u32
        } else {
            48_000
        };
        let channels = (asbd.channels_per_frame as u16).clamp(1, 2);
        let all_zero = samples.iter().all(|s| s.abs() < 1e-6);
        let source = if all_zero && !CGPreflightScreenCaptureAccess() {
            "macos_coreaudio_tap_tcc_denied"
        } else {
            "macos_coreaudio_tap"
        };
        let snapshot = AudioSnapshot::from_pcm_f32(&samples, source);
        let wav_bytes = Some(encode_wav_pcm16(&samples, sample_rate, channels));
        Ok(AudioCapture {
            sample_rate,
            channels,
            samples,
            wav_bytes,
            snapshot,
        })
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}
