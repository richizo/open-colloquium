//! Stands in for an agent CLI. Tests compile it with `rustc`, because the sandbox lets a CLI
//! execute only itself, so a script could not start its interpreter. It is configured by
//! `key=value` lines appended to the executable: nothing else that a test writes is readable.

use std::{
    env, fs,
    io::{self, Read, Write},
    net::TcpStream,
    process::exit,
};

const MARKER: &[u8] = b"\n#stub-config\n";

fn config() -> Vec<(String, String)> {
    let bytes = fs::read(env::current_exe().unwrap()).unwrap();
    let start = bytes
        .windows(MARKER.len())
        .rposition(|window| window == MARKER)
        .unwrap();
    String::from_utf8_lossy(&bytes[start + MARKER.len()..])
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn proxy_status(host: &str) -> String {
    let proxy = env::var("HTTPS_PROXY").unwrap();
    let mut stream = TcpStream::connect(proxy.trim_start_matches("http://")).unwrap();
    write!(stream, "CONNECT {host} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut reply = [0; 12];
    stream.read_exact(&mut reply).unwrap();
    String::from_utf8_lossy(&reply).into_owned()
}

fn main() {
    let config = config();
    let get = |key: &str| {
        let entry = config.iter().find(|(name, _)| name == key);
        entry.map_or("", |(_, value)| value.as_str())
    };
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let check = matches!(args[..], ["--version"] | ["auth" | "login", "status"]);
    if check && env::var_os("HTTPS_PROXY").is_some() {
        println!("a check was given network access");
        exit(9);
    }
    if check {
        eprintln!("{}", get("warning"));
    }
    match args[..] {
        ["--version"] => println!("{}", get("version")),
        ["auth" | "login", "status"] => {
            println!("{}", get("login_out"));
            eprintln!("{}", get("login_err"));
            exit(get("login_exit").parse().unwrap_or(0));
        }
        _ => answer(&args, get("read"), get("connect")),
    }
}

fn answer(args: &[&str], read: &str, connect: &str) {
    for arg in args {
        println!("arg {arg}");
    }
    for (name, value) in env::vars() {
        println!("env {name}={value}");
    }
    println!("cwd {}", env::current_dir().unwrap().display());
    println!("scratch files {}", fs::read_dir(".").unwrap().count());
    fs::write("left-behind", "x").unwrap();

    let calls = format!("{}/calls", env::var("HOME").unwrap());
    let previous = fs::read_to_string(&calls).unwrap_or_default();
    fs::write(&calls, format!("{previous}x")).unwrap();
    println!("previous calls {}", previous.len());

    if !read.is_empty() {
        println!("read {}", fs::read_to_string(read).unwrap_or("denied".into()));
    }
    if !connect.is_empty() {
        println!("proxy {}", proxy_status(connect));
    }
    let mut prompt = String::new();
    io::stdin().read_to_string(&mut prompt).unwrap();
    println!("prompt {prompt}");
}
