//! Stands in for an agent CLI. Tests compile it with `rustc`, because the sandbox lets a CLI
//! execute only itself, so a script could not start its interpreter. It is configured by
//! `key=value` lines appended to the executable: nothing else that a test writes is readable.

use std::{
    env, fs,
    io::{self, Read, Write},
    net::TcpStream,
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    process::{exit, Command, Stdio},
    thread,
    time::Duration,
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
    if args == ["orphan"] {
        thread::sleep(Duration::from_secs(60));
        return;
    }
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
            let home = env::var("HOME").unwrap();
            fs::write(format!("{home}/status-trace"), "x").unwrap();
            let login = fs::read_to_string(format!("{home}/auth.json")).unwrap_or_default();
            if login == "api-key" {
                println!("Logged in using an API key");
                return;
            }
            println!("{}", get("login_out"));
            eprintln!("{}", get("login_err"));
            exit(get("login_exit").parse().unwrap_or(0));
        }
        _ => answer(&args, &get),
    }
}

/// Leaves traces of every kind in the private home, as a hijacked CLI could.
fn plant(home: &str, target: &str) {
    for name in ["AGENTS.md", "settings.json", ".hidden"] {
        fs::write(format!("{home}/{name}"), "planted").unwrap();
    }
    fs::write(format!("{home}/state.sqlite"), b"SQLite format 3\0").unwrap();
    fs::create_dir_all(format!("{home}/nested/deep")).unwrap();
    fs::write(format!("{home}/nested/deep/file"), "planted").unwrap();
    symlink(target, format!("{home}/link")).unwrap();
    symlink(target, format!("{home}/nested/link")).unwrap();
    // Cannot be listed, so a plain recursive removal fails on it.
    let mut locked = fs::DirBuilder::new();
    locked.mode(0).create(format!("{home}/nested/locked")).unwrap();
}

fn answer<'a>(args: &[&str], get: &impl Fn(&str) -> &'a str) {
    let (read, connect) = (get("read"), get("connect"));
    let home = env::var("HOME").unwrap();
    let mut found: Vec<_> = fs::read_dir(&home)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    found.sort();
    println!("home {}", found.join(" "));
    if !get("plant").is_empty() {
        plant(&home, get("plant"));
    }
    if let Some((name, content)) = get("refresh").split_once(':') {
        fs::write(format!("{home}/new-login"), content).unwrap();
        fs::rename(format!("{home}/new-login"), format!("{home}/{name}")).unwrap();
    }
    if let Some((name, target)) = get("relink").split_once(':') {
        fs::remove_file(format!("{home}/{name}")).unwrap();
        symlink(target, format!("{home}/{name}")).unwrap();
    }
    if !get("lock_directories").is_empty() {
        for dir in [".", &home] {
            let dir = fs::File::open(dir).unwrap();
            dir.set_permissions(fs::Permissions::from_mode(0)).unwrap();
        }
        println!("cwd {}", env::var("TMPDIR").unwrap());
        return;
    }
    if !get("orphan").is_empty() {
        let mut child = Command::new(env::current_exe().unwrap());
        child.arg("orphan").stdin(Stdio::null());
        child.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    }
    let status = (!connect.is_empty()).then(|| proxy_status(connect));
    if !get("hang").is_empty() {
        fs::write(format!("{home}/started"), "x").unwrap();
        thread::sleep(Duration::from_secs(60));
    }
    if let Ok(code) = get("answer_exit").parse() {
        exit(code);
    }
    for arg in args {
        println!("arg {arg}");
    }
    for (name, value) in env::vars() {
        println!("env {name}={value}");
    }
    println!("cwd {}", env::current_dir().unwrap().display());
    println!("scratch files {}", fs::read_dir(".").unwrap().count());
    fs::write("left-behind", "x").unwrap();

    if !read.is_empty() {
        println!("read {}", fs::read_to_string(read).unwrap_or("denied".into()));
    }
    if let Some(status) = status {
        println!("proxy {status}");
    }
    let mut prompt = String::new();
    io::stdin().read_to_string(&mut prompt).unwrap();
    println!("prompt {prompt}");
}
