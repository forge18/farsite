//! Start a fixture executable and a loopback engine service to verify process ownership.
use crate::{Result, engine_client, launch::OwnedGame};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn executable(path: &Path, script: &str) -> Result<()> {
    fs::write(path, script)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn serve_startup(listener: TcpListener) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    for ready in [false, true] {
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e),
            }
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        assert_eq!(line, "GET /state HTTP/1.1\r\n");
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
        }
        let body = format!(r#"{{"engine_instance_id":"fixture","ready":{ready}}}"#);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
    }
    Ok(())
}

fn process_exists(pid: u32) -> Result<bool> {
    Ok(Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()?
        .success())
}

#[test]
fn launches_a_bob_build_after_readiness_and_reaps_its_engine() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let root = sandbox.path();
    let build = root.join("build/default");
    fs::create_dir_all(&build)?;
    fs::write(root.join("game.project"), "[project]\ntitle = Fixture\n")?;
    let project = build.join("game.projectc");
    fs::write(&project, "fixture")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let engine = root.join("dmengine");
    executable(
        &engine,
        &format!(
            "#!/bin/sh\nset -eu\n\
        test \"$DM_SERVICE_PORT\" = dynamic\n\
        test \"$1\" = build/default/game.projectc\n\
        test -r game.project\n\
        test \"$2\" = --config=debugger.enabled=1\n\
        test \"$3\" = --config=debugger.address=127.0.0.1\n\
        test \"$4\" = --config=debugger.port=0\n\
        test \"$5\" = --config=debugger.wait=0\n\
        echo 'Engine service started on port {port}'\n\
        echo 'Lua DAP debugger listening on 127.0.0.1:40612'\n\
        echo 'Initialized Remotery (ws://127.0.0.1:40613/rmt)'\n\
        exec sleep 60\n"
        ),
    )?;
    let client = engine_client()?;
    thread::scope(|scope| {
        let peer = scope.spawn(|| serve_startup(listener));
        let game = OwnedGame::start(&client, &engine, &project)?;
        assert_eq!(game.port.get(), port);
        assert_eq!(game.debugger.map(|value| value.get()), Some(40612));
        assert_eq!(game.profiler.map(|value| value.get()), Some(40613));
        let pid = game.pid()?.get();
        assert!(process_exists(pid)?);
        drop(game);
        assert!(!process_exists(pid)?);
        peer.join().map_err(|_| "launch HTTP peer panicked")??;
        Ok(())
    })
}

#[test]
fn launch_rejects_source_files_and_reports_early_engine_exit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let engine = root.path().join("dmengine");
    executable(
        &engine,
        "#!/bin/sh\necho 'fixture engine failed' >&2\nexit 19\n",
    )?;
    let source = root.path().join("game.project");
    let compiled = root.path().join("game.projectc");
    fs::write(&source, "")?;
    fs::write(&compiled, "")?;
    let client = engine_client()?;
    let Err(source_error) = OwnedGame::start(&client, &engine, &source) else {
        return Err("launch accepted source manifest".into());
    };
    assert!(source_error.to_string().contains("Bob-built game.projectc"));
    let Err(engine_error) = OwnedGame::start(&client, &engine, &compiled) else {
        return Err("launch accepted failed engine".into());
    };
    assert!(engine_error.to_string().contains("fixture engine failed"));
    Ok(())
}
