//! 100-site agent benchmark runner measuring task success rate, turns/task,
//! tokens/task, MB/session, and p50/p95 latency across the local fixture corpus.

use farsite_daemon::{DaemonConfig, DaemonState};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{EngineKind, FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Deserialize)]
struct Manifest {
    pages: Vec<PageEntry>,
}

#[derive(Deserialize)]
struct PageEntry {
    file: String,
}

#[derive(Serialize)]
struct BenchReport {
    sites_tested: usize,
    tasks_succeeded: usize,
    success_rate_pct: f64,
    avg_turns_per_task: f64,
    avg_tokens_per_task: f64,
    peak_mb_per_session: f64,
    p50_ms: u64,
    p95_ms: u64,
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let corpus_count: usize = args
        .windows(2)
        .find(|w| w[0] == "--corpus")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(100);
    let report_path: PathBuf = args
        .windows(2)
        .find(|w| w[0] == "--report")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| PathBuf::from("benchmarks/latest.json"));

    let corpus_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/corpus");
    let manifest: Manifest =
        serde_json::from_str(&std::fs::read_to_string(corpus_root.join("manifest.json")).unwrap())
            .unwrap();
    let server = CorpusServer::start(&corpus_root).await.unwrap();

    let mut state = DaemonState::new(DaemonConfig {
        max_sessions: corpus_count.max(64),
        max_tabs_per_session: 4,
        ..DaemonConfig::default()
    });

    let mut succeeded = 0usize;
    let mut total_turns = 0usize;
    let mut total_tokens = 0usize;
    let mut peak_bytes = 0usize;
    let mut latencies_ms: Vec<u64> = Vec::with_capacity(corpus_count);

    for i in 0..corpus_count {
        let page = &manifest.pages[i % manifest.pages.len()];
        let sid = format!("bench-{i}");
        let url = format!("{}/{}", server.base_url(), page.file);
        let t0 = Instant::now();

        let open_resp = state
            .handle_request(IpcRequest {
                options: RequestOptions {
                    session: Some(sid.clone()),
                    engine: EngineKind::Chrome,
                    ..Default::default()
                },
                command: IpcCommand::Open {
                    url,
                    headed: false,
                },
            })
            .await;

        let mut turns = 1usize;
        let mut tokens = 0usize;
        let mut ok = false;

        if let IpcResponse::Map(ref map) = open_resp {
            tokens += map.format_compact().len().div_ceil(4);
            ok = !map.regions.is_empty();

            // Turn 2: Prune4Web `find` query
            let find_resp = state
                .handle_request(IpcRequest {
                    options: RequestOptions {
                        session: Some(sid.clone()),
                    engine: EngineKind::Chrome,
                        ..Default::default()
                    },
                    command: IpcCommand::Find(FindQuery {
                        query: String::new(),
                        role: None,
                        region: None,
                        limit: 5,
                        ..FindQuery::default()
                    }),
                })
                .await;
            turns += 1;
            if let IpcResponse::Json { ref value } = find_resp {
                tokens += value.to_string().len().div_ceil(4);
            }
        }

        let perf_resp = state
            .handle_request(IpcRequest {
                options: RequestOptions {
                    session: Some(sid.clone()),
                    engine: EngineKind::Chrome,
                    ..Default::default()
                },
                command: IpcCommand::Perf,
            })
            .await;
        if let IpcResponse::Json { value } = perf_resp
            && let Some(mem) = value["estimated_mem_bytes"].as_u64()
        {
            peak_bytes = peak_bytes.max(mem as usize);
        }

        let _ = state.close_session(&sid).await;

        latencies_ms.push(t0.elapsed().as_millis() as u64);
        if ok {
            succeeded += 1;
        }
        total_turns += turns;
        total_tokens += tokens;
    }

    latencies_ms.sort_unstable();
    let p50 = latencies_ms.get(latencies_ms.len() / 2).copied().unwrap_or(0);
    let p95 = latencies_ms
        .get((latencies_ms.len() * 95) / 100)
        .copied()
        .unwrap_or(0);

    let report = BenchReport {
        sites_tested: corpus_count,
        tasks_succeeded: succeeded,
        success_rate_pct: (succeeded as f64 / corpus_count.max(1) as f64) * 100.0,
        avg_turns_per_task: total_turns as f64 / corpus_count.max(1) as f64,
        avg_tokens_per_task: total_tokens as f64 / corpus_count.max(1) as f64,
        peak_mb_per_session: peak_bytes as f64 / (1024.0 * 1024.0),
        p50_ms: p50,
        p95_ms: p95,
    };

    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(&report).unwrap();
    std::fs::write(&report_path, &json).unwrap();
    println!("{json}");
}
