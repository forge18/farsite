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
}
