//! Local executable for the MCP launcher tests. No package runtime or network.

use std::io::{self, BufRead, Read, Write};
use std::process::{self, Command, Stdio};
use std::time::Duration;

fn main() {
    if let Some(path) = std::env::var_os("MCP_FIXTURE_STARTED") {
        std::fs::write(path, "").unwrap();
    }
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("info") => {
            assert_eq!(args, ["info", "--format", "{{.ServerVersion}}"]);
            if let Some(log) = std::env::var_os("MCP_FIXTURE_DOCKER_PROBE") {
                let docker = std::env::current_exe().unwrap().canonicalize().unwrap();
                let invocation = format!("{}\n{}\n", docker.display(), args.join(" "));
                std::fs::write(log, invocation).unwrap();
            }
            println!("fixture-docker-version");
            return;
        }
        Some("descendant") => {
            println!("descendant-ready");
            std::thread::sleep(Duration::from_secs(12));
            return;
        }
        Some(path) if path.ends_with("npx-cli.js") => {
            assert!(std::path::Path::new(path).is_file());
            args.remove(0);
        }
        _ => {}
    }
    for arg in args {
        println!("arg:{arg}");
    }
    for key in ["REDIS_URL", "REDIS_PWD", "CONTEXT_RETRIEVER_AGENT_KEY"] {
        if let Ok(value) = std::env::var(key) {
            println!("env:{key}={value}");
        }
    }
    if let Ok(mode) = std::env::var("MCP_FIXTURE_MODE") {
        eprintln!("runner-stderr");
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line).unwrap();
        print!("stdin:{line}");
        io::stdout().flush().unwrap();
        if mode == "status" {
            process::exit(29);
        }
        if matches!(mode.as_str(), "eof" | "socket-eof") {
            io::stdin().lock().read_to_end(&mut Vec::new()).unwrap();
            process::exit(29);
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("descendant")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        if mode == "child-exit" {
            process::exit(29);
        }
        let _ = child.wait();
    }
}
