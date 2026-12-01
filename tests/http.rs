//! Tests of `std::http`, an optional library, against a server run here.
//! Those that link are skipped if clang or libcurl is missing.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

const CLIENT: &str = "tests/http/client.pk";

fn run(tool: &str, args: &[&str]) -> Output {
    Command::new(tool).args(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("pklang-http-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join(name)
}

/// Whether the C compiler that the tools link with finds libcurl.
fn can_link() -> bool {
    let compiler = if cfg!(feature = "inkwell") {
        std::env::var("CC").unwrap_or_else(|_| "cc".to_owned())
    } else {
        "clang".to_owned()
    };
    let output = scratch("probe");
    let links = |library: &str| {
        Command::new(&compiler)
            .args(["-shared", "-o", output.to_str().unwrap(), library])
            .output()
            .is_ok_and(|output| output.status.success())
    };
    let found = links("-lcurl") || links("-l:libcurl.so.4");
    if !found {
        eprintln!("skipping: libcurl not found");
    }
    found
}

/// Answers one request.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let path = words.next().unwrap_or_default().to_owned();

    let mut length = 0;
    let mut notable = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        let (name, value) = header.trim().split_once(':').unwrap_or_default();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "content-type" | "expect" => notable.push(value.trim().to_owned()),
            name if name.starts_with("x-") => notable.push(format!("{name}={}", value.trim())),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let (status, extra, reply) = match path.as_str() {
        "/echo" => {
            let body = text(&body).replace('\0', "0");
            let reply = format!("{method} {} <{body}>", notable.join(";"));
            ("200 OK", "", reply.into_bytes())
        }
        "/redirect" => ("302 Found", "Location: /echo\r\n", b"moved".to_vec()),
        "/tofile" => (
            "302 Found",
            "Location: file:///etc/hostname\r\n",
            Vec::new(),
        ),
        "/empty" => ("204 No Content", "", Vec::new()),
        "/big" => ("200 OK", "", vec![1; 3_000_000]),
        "/slow" => {
            std::thread::sleep(Duration::from_secs(2));
            ("200 OK", "", b"late".to_vec())
        }
        _ => ("404 Not Found", "", b"nope".to_vec()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        reply.len()
    )?;
    if method != "HEAD" {
        stream.write_all(&reply)?;
    }
    Ok(())
}

/// Starts a server that runs until the tests end, returning its URL.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    url
}

const EXPECTED: &str = "\
get: 200 [GET  <>] 7
head: 200 [] 0
post: 200 [POST text/plain <hi=1>] 22
put: 200 [PUT application/json <{}>] 25
patch: 200 [PATCH text/plain <p>] 20
delete: 200 [DELETE  <>] 10
missing: 404 [nope] 4
redirect: 200 [GET  <>] 7
empty: 204 [] 0
to file: 302 failed [] 0
file: 0 failed [] 0
bad: 0 failed [] 0
binary: 200 [POST x-test=yes;x-empty=;application/octet-stream <a0b>] 55
again: 0 failed [] 0
no body: 200 [POST application/x-www-form-urlencoded <>] 41
0
inject: 0 failed [] 0
verb: 0 failed [] 0
302 5 /echo
-1
-1
big 3000000 3000000
streamed 3000000, kept 0
Stopped by on_data after 1
slow: 0 failed [] 0
a%20b%26c%2F~%22
";

fn check(output: &Output) {
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), EXPECTED);
}

#[test]
fn requests_reach_a_server() {
    if !can_link() {
        return;
    }
    let url = serve();
    for level in ["-O0", "-O2"] {
        let pkrun = env!("CARGO_BIN_EXE_pkrun");
        check(&run(pkrun, &["--use", "http", level, CLIENT, "--", &url]));
    }
}

#[test]
fn objects_link_with_the_library() {
    if !can_link() {
        return;
    }
    let (object, program) = (scratch("client.o"), scratch("client"));
    let (object, program) = (object.to_str().unwrap(), program.to_str().unwrap());
    let compiled = run(
        env!("CARGO_BIN_EXE_pkcc"),
        &["--use", "http", "-c", CLIENT, "-o", object],
    );
    assert!(compiled.status.success(), "{}", text(&compiled.stderr));
    let pkld = env!("CARGO_BIN_EXE_pkld");
    let linked = run(pkld, &["--use", "http", object, "-o", program]);
    assert!(linked.status.success(), "{}", text(&linked.stderr));
    check(&run(program, &[&serve()]));

    // Its code is in the library
    assert!(!run(pkld, &[object, "-o", program]).status.success());
}

#[test]
fn the_library_is_only_there_when_asked_for() {
    let pklint = env!("CARGO_BIN_EXE_pklint");
    let without = run(pklint, &[CLIENT]);
    assert_eq!(without.status.code(), Some(1));
    let errors = text(&without.stderr);
    let help = "help: `std::http` is an optional library; add `--use http`\n";
    assert!(errors.ends_with(help), "{errors}");

    let with = run(pklint, &["--use", "http", CLIENT]);
    assert!(with.status.success(), "{}", text(&with.stderr));

    // Nothing else mentions it
    let other = run(pklint, &["examples/errors.pk"]);
    assert!(!text(&other.stderr).contains("help:"));
}

#[test]
fn unknown_libraries_are_reported() {
    let output = run(
        env!("CARGO_BIN_EXE_pkcc"),
        &["--use", "ftp", "examples/hello.pk"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "error: there is no library `ftp`; there is: http\n"
    );
}
