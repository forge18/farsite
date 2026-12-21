//! NUL-framed inspector RPC. The reader resolves replies independently of event handling,
//! so a paused page, an intercepted request, or a dialog cannot block its own reply.

use crate::transport::WebKitError;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tokio::sync::{mpsc as async_mpsc, oneshot};

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>;

#[derive(Debug)]
pub(crate) struct Pipe {
    next_id: AtomicI64,
    pending: Pending,
    closed: Arc<AtomicBool>,
    writer: mpsc::Sender<Value>,
}

impl Pipe {
    pub(crate) fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> (Arc<Self>, async_mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::channel::<Value>();
        let (events, event_rx) = async_mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let replies = pending.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let reader_closed = closed.clone();
        let writer_closed = closed.clone();
        let writer_pending = pending.clone();
        std::thread::spawn(move || {
            let mut writer = writer;
            for message in rx {
                if serde_json::to_writer(&mut writer, &message).is_err()
                    || writer.write_all(&[0]).is_err()
                    || writer.flush().is_err()
                {
                    break;
                }
            }
            writer_closed.store(true, Ordering::Release);
            writer_pending.lock().unwrap().clear();
        });
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut frame = Vec::new();
            while let Ok(n) = reader.read_until(0, &mut frame) {
                if n == 0 || frame.last() != Some(&0) {
                    break;
                }
                frame.pop();
                if let Ok(message) = serde_json::from_slice::<Value>(&frame) {
                    let inner = if message["method"] == "Target.dispatchMessageFromTarget" {
                        message["params"]["message"]
                            .as_str()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    } else {
                        None
                    };
                    let worker_reply = inner
                        .as_ref()
                        .filter(|v| v["method"] == "Worker.dispatchMessageFromWorker")
                        .and_then(|v| v["params"]["message"].as_str())
                        .and_then(|s| serde_json::from_str::<Value>(s).ok());
                    let reply = worker_reply.as_ref().or(inner.as_ref()).unwrap_or(&message);
                    if let Some(id) = reply["id"].as_i64() {
                        if let Some(waiter) = replies.lock().unwrap().remove(&id) {
                            let _ = waiter.send(reply.clone());
                        }
                    } else if events.send(message).is_err() {
                        break;
                    }
                }
                frame.clear();
            }
            reader_closed.store(true, Ordering::Release);
            replies.lock().unwrap().clear();
        });
        (
            Arc::new(Self {
                next_id: AtomicI64::new(1),
                pending,
                closed,
                writer: tx,
            }),
            event_rx,
        )
    }

    fn register(
        &self,
        id: i64,
    ) -> Result<(PendingCall<'_>, oneshot::Receiver<Value>), WebKitError> {
        let mut pending = self.pending.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(transport("inspector pipe closed"));
        }
        let (tx, rx) = oneshot::channel();
        pending.insert(id, tx);
        Ok((PendingCall { pipe: self, id }, rx))
    }

    async fn request(&self, mut message: Value) -> Result<Value, WebKitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        message["id"] = json!(id);
        let (_call, rx) = self.register(id)?;
        self.writer
            .send(message)
            .map_err(|_| transport("inspector pipe closed"))?;
        wait_reply(rx).await
    }

    pub(crate) async fn root(&self, method: &str, params: Value) -> Result<Value, WebKitError> {
        self.request(json!({"method":method,"params":params})).await
    }

    pub(crate) async fn proxy(
        &self,
        page: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, WebKitError> {
        self.request(json!({"pageProxyId":page,"method":method,"params":params}))
            .await
    }

    pub(crate) async fn target(
        &self,
        page: &str,
        target: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, WebKitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (_call, rx) = self.register(id)?;
        let message = json!({"id":id,"method":method,"params":params}).to_string();
        self.proxy(
            page,
            "Target.sendMessageToTarget",
            json!({"targetId":target,"message":message}),
        )
        .await?;
        wait_reply(rx).await
    }

    pub(crate) async fn worker(
        &self,
        page: &str,
        target: &str,
        worker: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, WebKitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (_call, rx) = self.register(id)?;
        self.target(page, target, "Worker.sendMessageToWorker", json!({"workerId":worker,"message":json!({"id":id,"method":method,"params":params}).to_string()})).await?;
        wait_reply(rx).await
    }

    pub(crate) fn notify_target(&self, page: &str, target: &str, method: &str, params: Value) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let outer = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = json!({"id":id,"method":method,"params":params}).to_string();
        let _=self.writer.send(json!({"id":outer,"pageProxyId":page,"method":"Target.sendMessageToTarget","params":{"targetId":target,"message":message}}));
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.pending.lock().unwrap().clear();
        let _ = self
            .writer
            .send(json!({"id":-9999,"method":"Playwright.close","params":{}}));
    }
}

struct PendingCall<'a> {
    pipe: &'a Pipe,
    id: i64,
}
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.pipe.pending.lock().unwrap().remove(&self.id);
    }
}

async fn wait_reply(rx: oneshot::Receiver<Value>) -> Result<Value, WebKitError> {
    let message = tokio::time::timeout(Duration::from_secs(30), rx)
        .await
        .map_err(|_| transport("inspector RPC timed out"))?
        .map_err(|_| transport("inspector pipe closed"))?;
    if let Some(error) = message.get("error") {
        return Err(WebKitError::Protocol {
            error: error["code"].to_string(),
            message: error["message"]
                .as_str()
                .unwrap_or("inspector error")
                .to_string(),
        });
    }
    Ok(message["result"].clone())
}

pub(crate) fn transport(message: impl Into<String>) -> WebKitError {
    WebKitError::Transport(message.into())
}

// The standard library creates close-on-exec pipes. Copy both child ends to
// spare descriptors before mapping either, since fd 3 or 4 can already be in use.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn spawn(
    cmd: &mut std::process::Command,
) -> Result<
    (
        std::process::Child,
        std::io::PipeReader,
        std::io::PipeWriter,
    ),
    WebKitError,
> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    unsafe extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
        fn dup2(old: i32, new: i32) -> i32;
        fn close(fd: i32) -> i32;
    }
    let (child_read, parent_write) = std::io::pipe().map_err(|e| transport(e.to_string()))?;
    let (parent_read, child_write) = std::io::pipe().map_err(|e| transport(e.to_string()))?;
    let input = child_read.as_raw_fd();
    let output = child_write.as_raw_fd();
    cmd.process_group(0);
    // SAFETY: the pipe ends remain owned until spawn returns. Only async-signal-safe
    // system calls run in the child. F_DUPFD (0 on macOS/Linux) avoids collisions.
    unsafe {
        cmd.pre_exec(move || {
            let a = fcntl(input, 0, 5);
            if a < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let b = fcntl(output, 0, 5);
            if b < 0 {
                close(a);
                return Err(std::io::Error::last_os_error());
            }
            let result = if dup2(a, 3) < 0 || dup2(b, 4) < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            };
            close(a);
            close(b);
            result
        });
    }
    let child = cmd
        .spawn()
        .map_err(|e| WebKitError::Launch(e.to_string()))?;
    Ok((child, parent_read, parent_write))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn spawn(
    program: &std::path::Path,
    args: &[&str],
    extra_env: &[(&str, &std::ffi::OsStr)],
) -> Result<(WindowsChild, std::fs::File, std::fs::File), WebKitError> {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    type Handle = *mut c_void;
    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: Handle,
        inherit: i32,
    }
    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        x: u32,
        y: u32,
        x_size: u32,
        y_size: u32,
        x_chars: u32,
        y_chars: u32,
        fill_attribute: u32,
        flags: u32,
        show_window: u16,
        reserved_size: u16,
        reserved_data: *mut u8,
        stdin: Handle,
        stdout: Handle,
        stderr: Handle,
    }
    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        process_id: u32,
        thread_id: u32,
    }
    #[allow(non_snake_case)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            read: *mut Handle,
            write: *mut Handle,
            attributes: *mut SecurityAttributes,
            size: u32,
        ) -> i32;
        fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
        fn CreateProcessW(
            application: *const u16,
            command: *mut u16,
            process_attributes: *mut SecurityAttributes,
            thread_attributes: *mut SecurityAttributes,
            inherit_handles: i32,
            flags: u32,
            environment: *const c_void,
            directory: *const u16,
            startup: *mut StartupInfoW,
            information: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
        fn TerminateProcess(process: Handle, code: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }
    fn quoted(value: &OsStr) -> Vec<u16> {
        let value: Vec<u16> = value.encode_wide().collect();
        let mut result = vec![b'"' as u16];
        let mut slashes = 0usize;
        for unit in value {
            if unit == b'\\' as u16 {
                slashes += 1;
            } else if unit == b'"' as u16 {
                result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
                result.push(unit);
                slashes = 0;
            } else {
                result.extend(std::iter::repeat_n(b'\\' as u16, slashes));
                result.push(unit);
                slashes = 0;
            }
        }
        result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
        result.push(b'"' as u16);
        result
    }

    let mut attributes = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        descriptor: std::ptr::null_mut(),
        inherit: 1,
    };
    let (mut child_read, mut parent_write) = (std::ptr::null_mut(), std::ptr::null_mut());
    let (mut parent_read, mut child_write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: output pointers refer to writable HANDLE values and the attributes remain alive.
    if unsafe { CreatePipe(&mut child_read, &mut parent_write, &mut attributes, 0) } == 0 {
        return Err(WebKitError::Launch(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: CreatePipe returned owned handles; wrap them before creating the second pipe.
    let child_read = unsafe { OwnedHandle::from_raw_handle(child_read) };
    let parent_write = unsafe { OwnedHandle::from_raw_handle(parent_write) };
    // SAFETY: output pointers refer to writable HANDLE values and the attributes remain alive.
    if unsafe { CreatePipe(&mut parent_read, &mut child_write, &mut attributes, 0) } == 0 {
        return Err(WebKitError::Launch(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let parent_read = unsafe { OwnedHandle::from_raw_handle(parent_read) };
    let child_write = unsafe { OwnedHandle::from_raw_handle(child_write) };
    // SAFETY: these handle values are owned, and only the child ends should be inherited.
    if unsafe {
        SetHandleInformation(
            child_read.as_raw_handle() as Handle,
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    } == 0
        || unsafe {
            SetHandleInformation(
                child_write.as_raw_handle() as Handle,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        } == 0
        || unsafe {
            SetHandleInformation(
                parent_write.as_raw_handle() as Handle,
                HANDLE_FLAG_INHERIT,
                0,
            )
        } == 0
        || unsafe {
            SetHandleInformation(
                parent_read.as_raw_handle() as Handle,
                HANDLE_FLAG_INHERIT,
                0,
            )
        } == 0
    {
        return Err(WebKitError::Launch(
            std::io::Error::last_os_error().to_string(),
        ));
    }

    let mut reserved = build_crt_stdio_reserved(
        child_read.as_raw_handle() as usize,
        child_write.as_raw_handle() as usize,
    );
    let mut startup = StartupInfoW {
        cb: std::mem::size_of::<StartupInfoW>() as u32,
        reserved: std::ptr::null_mut(),
        desktop: std::ptr::null_mut(),
        title: std::ptr::null_mut(),
        x: 0,
        y: 0,
        x_size: 0,
        y_size: 0,
        x_chars: 0,
        y_chars: 0,
        fill_attribute: 0,
        flags: 0,
        show_window: 0,
        reserved_size: reserved.len() as u16,
        reserved_data: reserved.as_mut_ptr(),
        stdin: std::ptr::null_mut(),
        stdout: std::ptr::null_mut(),
        stderr: std::ptr::null_mut(),
    };
    let mut command = quoted(program.as_os_str());
    for arg in args {
        command.push(b' ' as u16);
        command.extend(quoted(OsStr::new(arg)));
    }
    command.push(0);
    let application = wide(program.as_os_str());
    let mut information = ProcessInformation {
        process: std::ptr::null_mut(),
        thread: std::ptr::null_mut(),
        process_id: 0,
        thread_id: 0,
    };
    let env_block = if extra_env.is_empty() {
        None
    } else {
        Some(build_windows_env_block(
            std::env::vars_os().collect(),
            extra_env,
        ))
    };
    let (flags, env_ptr) = match env_block.as_ref() {
        Some(block) => (
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr().cast(),
        ),
        None => (CREATE_NO_WINDOW, std::ptr::null()),
    };
    // SAFETY: all pointers refer to live, NUL-terminated or sized buffers for this call.
    if unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            1,
            flags,
            env_ptr,
            std::ptr::null(),
            &mut startup,
            &mut information,
        )
    } == 0
    {
        return Err(WebKitError::Launch(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: CreateProcessW returned a valid thread handle owned by the caller.
    unsafe { CloseHandle(information.thread) };
    let process = unsafe { OwnedHandle::from_raw_handle(information.process) };
    Ok((
        WindowsChild {
            process,
            process_id: information.process_id,
            exit_status: None,
        },
        std::fs::File::from(parent_read),
        std::fs::File::from(parent_write),
    ))
}

#[cfg(windows)]
pub(crate) struct WindowsChild {
    process: std::os::windows::io::OwnedHandle,
    process_id: u32,
    exit_status: Option<std::process::ExitStatus>,
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl WindowsChild {
    pub(crate) fn id(&self) -> u32 {
        self.process_id
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::ExitStatusExt;
        #[allow(non_snake_case)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
            fn GetExitCodeProcess(process: *mut std::ffi::c_void, code: *mut u32) -> i32;
        }
        if self.exit_status.is_some() {
            return Ok(self.exit_status);
        }
        // SAFETY: the owned process handle remains live for both calls.
        let result = unsafe { WaitForSingleObject(self.process.as_raw_handle() as _, 0) };
        if result == 258 {
            return Ok(None);
        }
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut code = 0;
        // SAFETY: code is writable and the process handle is valid.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle() as _, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let status = std::process::ExitStatus::from_raw(code);
        self.exit_status = Some(status);
        Ok(Some(status))
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        #[allow(non_snake_case)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateProcess(process: *mut std::ffi::c_void, code: u32) -> i32;
        }
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        // SAFETY: the owned process handle remains live for this call.
        if unsafe { TerminateProcess(self.process.as_raw_handle() as _, 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::ExitStatusExt;
        #[allow(non_snake_case)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
            fn GetExitCodeProcess(process: *mut std::ffi::c_void, code: *mut u32) -> i32;
        }
        if let Some(status) = self.exit_status {
            return Ok(status);
        }
        // SAFETY: the owned process handle remains live for both calls.
        if unsafe { WaitForSingleObject(self.process.as_raw_handle() as _, u32::MAX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut code = 0;
        // SAFETY: code is writable and the process handle is valid.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle() as _, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let status = std::process::ExitStatus::from_raw(code);
        self.exit_status = Some(status);
        Ok(status)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn export_windows_root_ca_bundle(
    dest: &std::path::Path,
) -> Option<std::path::PathBuf> {
    use std::ffi::c_void;

    const X509_ASN_ENCODING: u32 = 0x0000_0001;
    #[repr(C)]
    struct CertContext {
        encoding: u32,
        encoded: *const u8,
        encoded_len: u32,
        info: *mut c_void,
        store: *mut c_void,
    }
    #[allow(non_snake_case)]
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CertOpenSystemStoreW(prov: usize, subsystem: *const u16) -> *mut c_void;
        fn CertEnumCertificatesInStore(
            store: *mut c_void,
            prev: *const CertContext,
        ) -> *const CertContext;
        fn CertCloseStore(store: *mut c_void, flags: u32) -> i32;
    }

    let store_name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    // SAFETY: store_name is NUL-terminated UTF-16.
    let store = unsafe { CertOpenSystemStoreW(0, store_name.as_ptr()) };
    if store.is_null() {
        return None;
    }
    let mut ders: Vec<Vec<u8>> = Vec::new();
    let mut prev = std::ptr::null();
    loop {
        // SAFETY: store is valid and prev is either null or the previous enumerated context.
        let ctx = unsafe { CertEnumCertificatesInStore(store, prev) };
        if ctx.is_null() {
            break;
        }
        prev = ctx;
        // SAFETY: ctx is a valid CERT_CONTEXT owned by the store until the next enumeration step.
        let (encoding, ptr, len) = unsafe { ((*ctx).encoding, (*ctx).encoded, (*ctx).encoded_len) };
        if (encoding & X509_ASN_ENCODING) != 0 && !ptr.is_null() && len > 0 {
            // SAFETY: ptr points to len bytes of DER-encoded X.509 certificate data.
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            ders.push(bytes.to_vec());
        }
    }
    // SAFETY: store was opened by CertOpenSystemStoreW and is closed once.
    unsafe { CertCloseStore(store, 0) };
    if ders.is_empty() {
        return None;
    }
    let refs: Vec<&[u8]> = ders.iter().map(Vec::as_slice).collect();
    let pem = encode_pem_bundle(&refs);
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension(format!("pem.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, pem.as_bytes()).is_ok() {
        if std::fs::rename(&tmp, dest).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(dest, pem.as_bytes()).ok()?;
        }
        return Some(dest.to_path_buf());
    }
    None
}

#[cfg(any(windows, test))]
fn encode_pem_bundle(certs: &[&[u8]]) -> String {
    use base64::Engine as _;

    let mut out = String::new();
    for der in certs {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        out.push_str("-----BEGIN CERTIFICATE-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            if let Ok(line) = std::str::from_utf8(chunk) {
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push_str("-----END CERTIFICATE-----\n");
    }
    out
}

#[cfg(any(windows, test))]
fn os_to_utf16(value: &std::ffi::OsStr) -> Vec<u16> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        value.encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        value.to_string_lossy().encode_utf16().collect()
    }
}

#[cfg(any(windows, test))]
fn build_windows_env_block(
    mut entries: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    extra: &[(&str, &std::ffi::OsStr)],
) -> Vec<u16> {
    for (key, value) in extra {
        let exists = entries
            .iter()
            .any(|(existing, _)| existing.to_string_lossy().eq_ignore_ascii_case(key));
        if !exists {
            entries.push((std::ffi::OsString::from(key), value.to_os_string()));
        }
    }
    entries.sort_by(|(a, _), (b, _)| {
        let ak: Vec<u16> = a.to_string_lossy().to_uppercase().encode_utf16().collect();
        let bk: Vec<u16> = b.to_string_lossy().to_uppercase().encode_utf16().collect();
        ak.cmp(&bk)
    });
    let mut block = Vec::new();
    for (key, value) in entries {
        block.extend(os_to_utf16(&key));
        block.push(b'=' as u16);
        block.extend(os_to_utf16(&value));
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(any(windows, test))]
fn build_crt_stdio_reserved(fd3: usize, fd4: usize) -> Vec<u8> {
    const COUNT: usize = 5;
    const FOPEN_FPIPE: u8 = 0x01 | 0x08;
    let handle_size = std::mem::size_of::<usize>();
    let mut reserved = vec![0u8; 4 + COUNT + COUNT * handle_size];
    reserved[..4].copy_from_slice(&(COUNT as u32).to_le_bytes());
    reserved[4 + 3] = FOPEN_FPIPE;
    reserved[4 + 4] = FOPEN_FPIPE;
    let handle_offset = 4 + COUNT;
    for (slot, handle) in [(3usize, fd3), (4usize, fd4)] {
        let start = handle_offset + slot * handle_size;
        reserved[start..start + handle_size].copy_from_slice(&handle.to_ne_bytes());
    }
    reserved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn target_replies_and_unsolicited_events_are_demultiplexed() {
        let (browser_read, client_write) = std::io::pipe().unwrap();
        let (client_read, mut browser_write) = std::io::pipe().unwrap();
        let (client, mut events) = Pipe::connect(client_read, client_write);
        let peer = std::thread::spawn(move || {
            let mut reader = BufReader::new(browser_read);
            let mut buffer = Vec::new();
            reader.read_until(0, &mut buffer).unwrap();
            let outer: Value = serde_json::from_slice(&buffer[..buffer.len() - 1]).unwrap();
            let inner: Value =
                serde_json::from_str(outer["params"]["message"].as_str().unwrap()).unwrap();
            let event = json!({"method":"Target.dispatchMessageFromTarget","pageProxyId":"p","params":{"targetId":"t","message":json!({"method":"Page.loadEventFired"}).to_string()}});
            let answer = json!({"method":"Target.dispatchMessageFromTarget","pageProxyId":"p","params":{"targetId":"t","message":json!({"id":inner["id"],"result":{"value":42}}).to_string()}});
            for message in [event, answer, json!({"id":outer["id"],"result":{}})] {
                serde_json::to_writer(&mut browser_write, &message).unwrap();
                browser_write.write_all(&[0]).unwrap();
            }
        });
        let result = client
            .target("p", "t", "Runtime.evaluate", json!({}))
            .await
            .unwrap();
        assert_eq!(result["value"], 42);
        assert_eq!(events.recv().await.unwrap()["pageProxyId"], "p");
        peer.join().unwrap();
        assert!(client.root("Playwright.enable", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn worker_replies_traverse_both_inspector_envelopes() {
        let (browser_read, client_write) = std::io::pipe().unwrap();
        let (client_read, mut browser_write) = std::io::pipe().unwrap();
        let (client, _events) = Pipe::connect(client_read, client_write);
        let peer = std::thread::spawn(move || {
            let mut reader = BufReader::new(browser_read);
            let mut buffer = Vec::new();
            reader.read_until(0, &mut buffer).unwrap();
            let outer: Value = serde_json::from_slice(&buffer[..buffer.len() - 1]).unwrap();
            let inner: Value =
                serde_json::from_str(outer["params"]["message"].as_str().unwrap()).unwrap();
            assert_eq!(inner["method"], "Worker.sendMessageToWorker");
            let worker: Value =
                serde_json::from_str(inner["params"]["message"].as_str().unwrap()).unwrap();
            let worker_reply = json!({"method":"Worker.dispatchMessageFromWorker","params":{"workerId":"w","message":json!({"id":worker["id"],"result":{"value":42}}).to_string()}});
            let messages = [worker_reply, json!({"id":inner["id"],"result":{}})];
            for message in messages {
                let envelope = json!({"method":"Target.dispatchMessageFromTarget","params":{"targetId":"t","message":message.to_string()}});
                serde_json::to_writer(&mut browser_write, &envelope).unwrap();
                browser_write.write_all(&[0]).unwrap();
            }
            serde_json::to_writer(&mut browser_write, &json!({"id":outer["id"],"result":{}}))
                .unwrap();
            browser_write.write_all(&[0]).unwrap();
        });
        let result = client
            .worker("p", "t", "w", "Runtime.evaluate", json!({}))
            .await
            .unwrap();
        assert_eq!(result["value"], 42);
        peer.join().unwrap();
    }

    #[test]
    fn windows_crt_stdio_reserved_uses_u32_count_and_aligned_offsets() {
        let h_size = std::mem::size_of::<usize>();
        let buf = build_crt_stdio_reserved(0x1122, 0x3344);
        assert_eq!(buf.len(), 4 + 5 + 5 * h_size);
        assert_eq!(&buf[..4], &5u32.to_le_bytes());
        assert_eq!(&buf[4..9], &[0, 0, 0, 0x09, 0x09]);
        let fd3 = usize::from_ne_bytes(buf[9 + 3 * h_size..9 + 4 * h_size].try_into().unwrap());
        let fd4 = usize::from_ne_bytes(buf[9 + 4 * h_size..9 + 5 * h_size].try_into().unwrap());
        assert_eq!((fd3, fd4), (0x1122, 0x3344));
    }

    #[test]
    fn windows_ca_pem_bundle_wraps_der_certificates_at_64_columns() {
        let cert_a = vec![0x30u8; 60];
        let cert_b = vec![0x31u8; 12];
        let pem = encode_pem_bundle(&[&cert_a, &cert_b]);
        assert_eq!(pem.matches("-----BEGIN CERTIFICATE-----\n").count(), 2);
        assert_eq!(pem.matches("-----END CERTIFICATE-----\n").count(), 2);
        for line in pem.lines().filter(|l| !l.starts_with("-----")) {
            assert!(line.len() <= 64);
        }
    }

    #[test]
    fn windows_env_block_injects_missing_vars_preserves_existing_and_sorts() {
        use std::ffi::{OsStr, OsString};
        let base = vec![
            (OsString::from("Z_VAR"), OsString::from("1")),
            (OsString::from("curl_ca_bundle"), OsString::from("custom.pem")),
        ];
        let extra = [
            ("CURL_CA_BUNDLE", OsStr::new("fallback.pem")),
            ("SSL_CERT_FILE", OsStr::new("fallback.pem")),
        ];
        let block = build_windows_env_block(base, &extra);
        assert!(block.ends_with(&[0, 0]));
        let decoded = String::from_utf16(&block[..block.len() - 2]).unwrap();
        let vars: Vec<&str> = decoded.split('\0').collect();
        assert_eq!(
            vars,
            vec![
                "curl_ca_bundle=custom.pem",
                "SSL_CERT_FILE=fallback.pem",
                "Z_VAR=1",
            ]
        );
    }
}
