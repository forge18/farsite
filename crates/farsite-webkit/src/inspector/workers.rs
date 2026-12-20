//! Inspector worker sessions are nested RPC channels on a page target.
use super::Page;
use crate::{pipe::transport, transport::WebKitError};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub(super) struct Worker {
    pub target: String,
    pub worker_id: String,
    url: String,
    kind: String,
    nested: bool,
}

impl Page {
    pub(super) async fn add_worker(&self, target: &str, params: &Value) {
        let Some(id) = params["workerId"].as_str() else {
            return;
        };
        let worker = Worker {
            target: target.into(),
            worker_id: id.into(),
            url: params["url"].as_str().unwrap_or("").into(),
            kind: params["type"].as_str().unwrap_or("dedicated-worker").into(),
            nested: true,
        };
        self.state.lock().unwrap().workers.insert(id.into(), worker);
        if self
            .pipe
            .target(
                &self.id,
                target,
                "Worker.initialized",
                json!({"workerId":id}),
            )
            .await
            .is_err()
        {
            self.state.lock().unwrap().workers.remove(id);
        }
    }

    pub(super) async fn add_target_worker(&self, target: &str, info: &Value) {
        let worker = Worker {
            target: target.into(),
            worker_id: target.into(),
            url: info["url"].as_str().unwrap_or("").into(),
            kind: info["type"].as_str().unwrap_or("worker").into(),
            nested: false,
        };
        self.state
            .lock()
            .unwrap()
            .workers
            .insert(target.into(), worker);
        if info["isPaused"] == true
            && self
                .proxy("Target.resume", json!({"targetId":target}))
                .await
                .is_err()
        {
            self.state.lock().unwrap().workers.remove(target);
        }
    }

    pub(crate) fn list_workers(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .workers
            .values()
            .map(|w| json!({"worker_id":w.worker_id,"session_id":w.target,"url":w.url,"kind":w.kind,"type":w.kind}))
            .collect()
    }

    async fn worker_call(
        &self,
        worker: &Worker,
        method: &str,
        params: Value,
    ) -> Result<Value, WebKitError> {
        if worker.nested {
            self.pipe
                .worker(&self.id, &worker.target, &worker.worker_id, method, params)
                .await
        } else {
            self.pipe
                .target(&self.id, &worker.target, method, params)
                .await
        }
    }

    pub(crate) async fn eval_worker(
        &self,
        id: &str,
        expression: &str,
    ) -> Result<String, WebKitError> {
        let worker = self
            .state
            .lock()
            .unwrap()
            .workers
            .get(id)
            .cloned()
            .ok_or_else(|| transport(format!("unknown worker {id}")))?;
        let expression = format!(
            "(()=>{{const stringify=r=>typeof r==='string'?r:r===undefined?'undefined':JSON.stringify(r);const r=(0,eval)({});return r&&typeof r.then==='function'?r.then(stringify):stringify(r)}})()",
            json!(expression)
        );
        let mut result = self
            .worker_call(
                &worker,
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":false}),
            )
            .await?;
        if result["result"]["className"] == "Promise" || result["result"]["subtype"] == "promise" {
            result = self
                .worker_call(
                    &worker,
                    "Runtime.awaitPromise",
                    json!({"promiseObjectId":result["result"]["objectId"],"returnByValue":true}),
                )
                .await?;
        }
        if result["wasThrown"] == true {
            return Err(transport(format!(
                "JavaScript: {}",
                result["result"]["description"]
            )));
        }
        Ok(result["result"]["value"]
            .as_str()
            .unwrap_or("undefined")
            .to_string())
    }
}
