//! A client may close our stderr while we are still running — mcp-go closes
//! it on every shutdown, before waiting for the process. Logging must not
//! turn that into a panic (exit code 101).

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Serving {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    config: PathBuf,
}

/// The hub, initialized, with its stderr already closed by the client.
fn serve_with_stderr_closed(test: &str) -> Serving {
    let config = std::env::temp_dir().join(format!("nautilus-{test}-{}.toml", std::process::id()));
    std::fs::write(&config, "").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nautilus-mcp"))
        .args(["--android", "off", "--core", "off", "--poll", "50ms"])
        .arg("--config")
        .arg(&config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut s = Serving {
        stdin: child.stdin.take().unwrap(),
        stdout: BufReader::new(child.stdout.take().unwrap()),
        child,
        config,
    };
    writeln!(
        s.stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
    )
    .unwrap();
    assert!(s.read_line().contains("protocolVersion"));
    drop(s.child.stderr.take());
    s
}

impl Serving {
    fn read_line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        line
    }

    fn shut_down(mut self) -> Option<i32> {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        let _ = std::fs::remove_file(&self.config);
        status.code()
    }
}

#[test]
fn shutdown_exits_cleanly() {
    let s = serve_with_stderr_closed("shutdown");
    assert_eq!(s.shut_down(), Some(0));
}

#[test]
fn logging_while_serving_does_not_stop_the_server() {
    let mut s = serve_with_stderr_closed("serving");
    // A config edit is logged as it is picked up, then announced.
    std::fs::write(&s.config, "[wrapper.hello]\ncommand = \"echo hello\"\n").unwrap();
    let line = s.read_line();
    assert!(line.contains("tools/list_changed"), "got {line:?}");
    assert_eq!(s.shut_down(), Some(0));
}
