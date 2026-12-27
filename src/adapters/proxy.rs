//! Filtering CONNECT proxy: the only way out of the sandbox. The client is hostile.
//!
//! Known limits:
//! - Tunnels have no idle limit; they last until either side or the proxy closes them.
//! - Clients are not authenticated, so any local process can use the port while a job runs.
//! - The TLS server name inside a tunnel is not compared with the CONNECT host.
//! - Devices on the local network with a global IPv6 address, or a router's public IPv4
//!   address, look like any public host and are reachable on port 443.

use crate::protocol::Egress;
use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener as StdListener, UdpSocket},
    pin::Pin,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use hyper::{
    body::Incoming,
    header::{HeaderValue, ALLOW, CONTENT_LENGTH, TRANSFER_ENCODING},
    server::conn::http1,
    service::service_fn,
    upgrade::OnUpgrade,
    Method, Request, Response, StatusCode, Uri,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    net::{TcpListener, TcpStream},
    runtime::Builder,
    sync::{oneshot, Semaphore},
    time::timeout,
};

const HTTPS: u16 = 443;
const MAX_CONNECTIONS: usize = 64;
const MAX_REQUEST_BYTES: usize = 8 * 1024;
pub(crate) const MAX_RECORDS: usize = 1024;
const MAX_DIALS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub enum Hosts {
    AnyPublic,
    /// Exact host names, ignoring case and a trailing dot.
    Only(Vec<String>),
}

type Pending<T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send>>;

/// What tests replace so that they need no internet.
struct Network {
    port: u16,
    request_timeout: Duration,
    /// Applies to the lookup, then again to all connection attempts together.
    connect_timeout: Duration,
    resolve: Box<dyn Fn(String) -> Pending<Vec<IpAddr>> + Send + Sync>,
    connect: Box<dyn Fn(SocketAddr) -> Pending<TcpStream> + Send + Sync>,
}

impl Network {
    fn real() -> Self {
        Self {
            port: HTTPS,
            request_timeout: REQUEST_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
            resolve: Box::new(|host| Box::pin(resolve(host))),
            connect: Box::new(|address| Box::pin(connect(address))),
        }
    }
}

#[derive(Default)]
struct State {
    refused: Vec<String>,
    contacted: Vec<String>,
}

struct Policy {
    hosts: Hosts,
    network: Network,
    state: Mutex<State>,
}

/// One job's proxy. Dropping it stops the listener and closes open tunnels. A name
/// lookup cannot be cancelled, so its thread may briefly outlive the proxy.
pub struct Proxy {
    port: u16,
    policy: Arc<Policy>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Proxy {
    pub fn start(hosts: Hosts) -> io::Result<Self> {
        Self::start_with(hosts, Network::real())
    }

    fn start_with(hosts: Hosts, network: Network) -> io::Result<Self> {
        let hosts = match hosts {
            Hosts::Only(names) => Hosts::Only(names.iter().map(|n| normalize(n)).collect()),
            any => any,
        };
        let policy = Arc::new(Policy {
            hosts,
            network,
            state: Mutex::default(),
        });
        let listener = StdListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let runtime = Builder::new_current_thread()
            .max_blocking_threads(MAX_CONNECTIONS)
            .enable_all()
            .build()?;
        let listener = {
            let _context = runtime.enter();
            TcpListener::from_std(listener)?
        };
        let (stop, stopped) = oneshot::channel();
        runtime.spawn(accept(listener, policy.clone()));
        let worker = thread::Builder::new()
            .name("job-proxy".into())
            .spawn(move || {
                let _ = runtime.block_on(stopped);
                // A plain drop would wait for lookups, which cannot be cancelled.
                runtime.shutdown_background();
            })?;
        Ok(Self {
            port,
            policy,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    /// Port on 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Distinct `host:port` destinations that were refused or did not resolve.
    pub fn refused(&self) -> Vec<String> {
        self.policy.state.lock().unwrap().refused.clone()
    }

    /// Distinct hosts to which a connection was attempted.
    pub fn contacted(&self) -> Vec<String> {
        self.policy.state.lock().unwrap().contacted.clone()
    }

    /// Stops the proxy and says where the client went. Nothing can be contacted afterwards.
    pub fn finish(self) -> Egress {
        let policy = self.policy.clone();
        drop(self);
        let state = policy.state.lock().unwrap();
        Egress {
            contacted: state.contacted.clone(),
            refused: state.refused.clone(),
            omitted: 0,
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn accept(listener: TcpListener, policy: Arc<Policy>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok((client, _)) = listener.accept().await else {
            // Out of file descriptors, most likely: retrying at once would spin.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        if let Ok(slot) = slots.clone().try_acquire_owned() {
            let policy = policy.clone();
            tokio::spawn(async move {
                serve(client, &policy).await;
                drop(slot);
            });
        }
    }
}

async fn serve(client: TcpStream, policy: &Policy) {
    let _ = client.set_nodelay(true);
    let accepted = Mutex::new(None);
    let service = service_fn(|mut request: Request<Incoming>| {
        let accepted = &accepted;
        async move {
            let mut response = Response::new(String::new());
            match policy.open(&request).await {
                Ok(upstream) => {
                    *accepted.lock().unwrap() = Some((hyper::upgrade::on(&mut request), upstream));
                }
                Err(status) => {
                    *response.status_mut() = status;
                    if status == StatusCode::METHOD_NOT_ALLOWED {
                        let allowed = HeaderValue::from_static("CONNECT");
                        response.headers_mut().insert(ALLOW, allowed);
                    }
                }
            }
            Ok::<_, std::convert::Infallible>(response)
        }
    });
    let served = http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(MAX_REQUEST_BYTES)
        .timer(TokioTimer::new())
        .header_read_timeout(policy.network.request_timeout)
        .serve_connection(TokioIo::new(client), service)
        .with_upgrades()
        .await;
    let accepted: Option<(OnUpgrade, TcpStream)> = accepted.into_inner().unwrap();
    if let (Ok(()), Some((upgrade, mut upstream))) = (served, accepted) {
        if let Ok(client) = upgrade.await {
            // The upgraded stream first replays what hyper read past the header.
            let mut client = TokioIo::new(client);
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        }
    }
}

struct Target {
    host: String,
    literal: Option<IpAddr>,
    port: u16,
}

impl Target {
    /// Strict `host:port`; `None` if malformed.
    fn parse(uri: &Uri) -> Option<Self> {
        if uri.scheme().is_some() || uri.path_and_query().is_some() {
            return None;
        }
        let (host, port) = uri.authority()?.as_str().rsplit_once(':')?;
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port = port.parse().ok()?;
        let (host, literal) = match host.strip_prefix('[') {
            Some(rest) => {
                let address: Ipv6Addr = rest.strip_suffix(']')?.parse().ok()?;
                (address.to_string(), Some(address.into()))
            }
            None => {
                let host = normalize(host);
                if !is_host_name(&host) {
                    return None;
                }
                let literal = host.parse::<Ipv4Addr>().ok().map(IpAddr::from);
                (host, literal)
            }
        };
        Some(Self {
            host,
            literal,
            port,
        })
    }

    fn label(&self) -> String {
        match self.literal {
            Some(address) => SocketAddr::new(address, self.port).to_string(),
            None => format!("{}:{}", self.host, self.port),
        }
    }
}

fn normalize(host: &str) -> String {
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}

fn is_host_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// System resolvers read names like `127.1` or `0x7f000001` as IPv4 addresses.
fn looks_numeric(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or(host);
    last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Policy {
    async fn open(&self, request: &Request<Incoming>) -> Result<TcpStream, StatusCode> {
        if request.method() != Method::CONNECT {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let headers = request.headers();
        // A body would blur where the header ends and the tunnel begins.
        if headers.contains_key(CONTENT_LENGTH) || headers.contains_key(TRANSFER_ENCODING) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let target = Target::parse(request.uri()).ok_or(StatusCode::BAD_REQUEST)?;
        // Decided before any lookup, which alone would carry data to the name's owner.
        if !self.allows(&target) {
            return Err(self.refuse(&target, StatusCode::FORBIDDEN));
        }
        self.dial(&target).await
    }

    fn allows(&self, target: &Target) -> bool {
        target.port == self.network.port
            && (target.literal.is_some() || !looks_numeric(&target.host))
            && match &self.hosts {
                Hosts::AnyPublic => true,
                Hosts::Only(names) => names.contains(&target.host),
            }
    }

    /// Resolves once, checks every address and connects only to those checked.
    async fn dial(&self, target: &Target) -> Result<TcpStream, StatusCode> {
        let limit = self.network.connect_timeout;
        let addresses = match target.literal {
            Some(address) => vec![address],
            None => match timeout(limit, (self.network.resolve)(target.host.clone())).await {
                Ok(Ok(addresses)) => addresses,
                _ => Vec::new(),
            },
        };
        if addresses.is_empty() {
            return Err(self.refuse(target, StatusCode::BAD_GATEWAY));
        }
        if !addresses.iter().copied().all(is_public) || !self.record_contact(&target.host) {
            return Err(self.refuse(target, StatusCode::FORBIDDEN));
        }
        let deadline = Instant::now() + limit;
        let dials = addresses.len().min(MAX_DIALS);
        for (index, address) in addresses.into_iter().take(dials).enumerate() {
            let address = SocketAddr::new(address, target.port);
            // An equal share each, so that a silent address cannot use up all the time.
            let left = deadline.saturating_duration_since(Instant::now());
            let share = left / (dials - index) as u32;
            if let Ok(Ok(upstream)) = timeout(share, (self.network.connect)(address)).await {
                let _ = upstream.set_nodelay(true);
                return Ok(upstream);
            }
        }
        Err(StatusCode::BAD_GATEWAY)
    }

    fn refuse(&self, target: &Target, status: StatusCode) -> StatusCode {
        record(&mut self.state.lock().unwrap().refused, target.label());
        status
    }

    /// False when the record is full: an unrecorded contact must not happen.
    fn record_contact(&self, host: &str) -> bool {
        record(&mut self.state.lock().unwrap().contacted, host.to_string())
    }
}

/// Bounded, because the client chooses the entries.
fn record(entries: &mut Vec<String>, entry: String) -> bool {
    if entries.contains(&entry) {
        return true;
    }
    let fits = entries.len() < MAX_RECORDS;
    if fits {
        entries.push(entry);
    }
    fits
}

async fn resolve(host: String) -> io::Result<Vec<IpAddr>> {
    // The final dot keeps the resolver from appending local search domains.
    let addresses = tokio::net::lookup_host((format!("{host}."), HTTPS)).await?;
    Ok(addresses.map(|address| address.ip()).collect())
}

async fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    // This machine may own a public address, which would expose its local services.
    // Only a local address can be bound; where the system allows any, all are refused.
    if UdpSocket::bind((address.ip(), 0)).is_ok() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let stream = TcpStream::connect(address).await?;
    if stream.local_addr()?.ip() == address.ip() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// Follows the IANA special-purpose address registries.
fn is_public_v4(address: Ipv4Addr) -> bool {
    !matches!(
        address.octets(),
        [0 | 10 | 127, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            | [224..=255, ..]
    )
}

/// Only global unicast (2000::/3) can pass, which already excludes IPv4-mapped,
/// IPv4-compatible and NAT64 addresses as well as local and multicast ones.
fn is_public_v6(address: Ipv6Addr) -> bool {
    let segments = address.segments();
    let special = matches!(
        segments,
        // Protocol assignments, including Teredo and benchmarking.
        [0x2001, 0..=0x01ff, ..]
            // Documentation.
            | [0x2001, 0x0db8, ..]
            | [0x3fff, 0..=0x0fff, ..]
            // 6to4.
            | [0x2002, ..]
            // ISATAP interface identifiers embed an IPv4 address.
            | [_, _, _, _, 0 | 0x0200, 0x5efe, _, _]
    );
    segments[0] & 0xe000 == 0x2000 && !special
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{ErrorKind, Read, Write},
        net::{Shutdown, TcpListener as StdListener, TcpStream as StdStream},
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
    };

    const PUBLIC: &str = "93.184.215.14";
    const UNREACHABLE: &str = "93.184.215.15";
    const SILENT: &str = "93.184.215.16";

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    /// Resolves every name to `addresses` and sends every upstream connection to a local listener.
    struct Lab {
        proxy: Proxy,
        upstream: StdListener,
        dialled: Arc<Mutex<Vec<SocketAddr>>>,
        lookups: Arc<AtomicUsize>,
    }

    fn lab_with(hosts: Hosts, addresses: &[&str], timeout: Duration) -> Lab {
        let upstream = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = upstream.local_addr().unwrap();
        let addresses: Vec<IpAddr> = addresses.iter().map(|a| ip(a)).collect();
        let dialled = Arc::new(Mutex::new(Vec::new()));
        let lookups = Arc::new(AtomicUsize::new(0));
        let (log, count) = (dialled.clone(), lookups.clone());
        let proxy = Proxy::start_with(
            hosts,
            Network {
                port: 443,
                request_timeout: timeout,
                connect_timeout: timeout,
                resolve: Box::new(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                    let addresses = addresses.clone();
                    Box::pin(async move { Ok(addresses) })
                }),
                connect: Box::new(move |address| {
                    log.lock().unwrap().push(address);
                    Box::pin(async move {
                        if address.ip() == ip(UNREACHABLE) {
                            return Err(ErrorKind::ConnectionRefused.into());
                        }
                        if address.ip() == ip(SILENT) {
                            std::future::pending::<()>().await;
                        }
                        TcpStream::connect(target).await
                    })
                }),
            },
        )
        .unwrap();
        Lab {
            proxy,
            upstream,
            dialled,
            lookups,
        }
    }

    fn lab(hosts: Hosts, addresses: &[&str]) -> Lab {
        lab_with(hosts, addresses, Duration::from_secs(5))
    }

    impl Lab {
        fn open(&self) -> StdStream {
            let client = StdStream::connect((Ipv4Addr::LOCALHOST, self.proxy.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            client
        }

        fn send(&self, request: &[u8]) -> StdStream {
            let mut client = self.open();
            client.write_all(request).unwrap();
            client
        }

        fn connect(&self, authority: &str) -> StdStream {
            self.send(format!("CONNECT {authority} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        }

        /// Status code of a refused request, whose connection must then end.
        fn status(&self, authority: &str) -> u16 {
            final_status(self.connect(authority))
        }

        fn tunnel(&self, authority: &str) -> (StdStream, StdStream) {
            let mut client = self.connect(authority);
            assert_eq!(status(&read_head(&mut client)), 200);
            let (server, _) = self.upstream.accept().unwrap();
            server
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            (client, server)
        }

        fn assert_nothing_dialled(&self) {
            assert_eq!(*self.dialled.lock().unwrap(), []);
        }
    }

    fn read_head(stream: &mut StdStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    fn status(head: &str) -> u16 {
        head.split(' ').nth(1).unwrap().parse().unwrap()
    }

    fn final_status(mut client: StdStream) -> u16 {
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        status(&response)
    }

    /// The peer closed or reset the connection without sending anything.
    fn assert_closed(stream: &mut StdStream) {
        match stream.read(&mut [0; 64]) {
            Ok(count) => assert_eq!(count, 0),
            Err(error) => assert_ne!(error.kind(), ErrorKind::WouldBlock),
        }
    }

    fn only(hosts: &[&str]) -> Hosts {
        Hosts::Only(hosts.iter().map(|h| h.to_string()).collect())
    }

    #[test]
    fn tunnels_an_allowed_host() {
        for hosts in [Hosts::AnyPublic, only(&["api.example.com"])] {
            let lab = lab(hosts, &[PUBLIC]);
            let (mut client, mut server) = lab.tunnel("api.example.com:443");
            let mut buffer = [0; 4];
            client.write_all(b"ping").unwrap();
            server.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"ping");
            server.write_all(b"pong").unwrap();
            client.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"pong");
            assert_eq!(
                *lab.dialled.lock().unwrap(),
                [SocketAddr::new(ip(PUBLIC), 443)]
            );
            assert_eq!(lab.lookups.load(Ordering::SeqCst), 1);
            assert_eq!(lab.proxy.contacted(), ["api.example.com"]);
            assert!(lab.proxy.refused().is_empty());
        }
    }

    #[test]
    fn half_closed_tunnel_still_delivers_the_answer() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        let (mut client, mut server) = lab.tunnel("example.com:443");
        client.write_all(b"question").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut text = String::new();
        server.read_to_string(&mut text).unwrap();
        assert_eq!(text, "question");
        server.write_all(b"answer").unwrap();
        drop(server);
        text.clear();
        client.read_to_string(&mut text).unwrap();
        assert_eq!(text, "answer");
    }

    #[test]
    fn bytes_after_the_header_reach_only_the_checked_destination() {
        let lab = lab(only(&["good.example"]), &[PUBLIC]);
        let second = "CONNECT evil.example:443 HTTP/1.1\r\n\r\n";
        let mut client =
            lab.send(format!("CONNECT good.example:443 HTTP/1.1\r\n\r\n{second}").as_bytes());
        assert_eq!(status(&read_head(&mut client)), 200);
        let (mut server, _) = lab.upstream.accept().unwrap();
        let mut buffer = vec![0; second.len()];
        server.read_exact(&mut buffer).unwrap();
        assert_eq!(buffer, second.as_bytes());
        assert_eq!(lab.dialled.lock().unwrap().len(), 1);

        let client = lab.send(
            b"CONNECT evil.example:443 HTTP/1.1\r\n\r\nCONNECT good.example:443 HTTP/1.1\r\n\r\n",
        );
        assert_eq!(final_status(client), 403);
        assert_eq!(lab.dialled.lock().unwrap().len(), 1);
    }

    #[test]
    fn refuses_other_ports() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        assert_eq!(lab.status("example.com:80"), 403);
        assert_eq!(lab.proxy.refused(), ["example.com:80"]);
        assert_eq!(lab.lookups.load(Ordering::SeqCst), 0);
        lab.assert_nothing_dialled();
    }

    #[test]
    fn refuses_unlisted_host() {
        let lab = lab(only(&["api.example.com"]), &[PUBLIC]);
        for host in [
            "example.com",
            "evil.api.example.com",
            "api.example.com.evil.net",
            PUBLIC,
        ] {
            let authority = format!("{host}:443");
            assert_eq!(lab.status(&authority), 403, "{host}");
            assert!(lab.proxy.refused().contains(&authority));
        }
        // A lookup alone would already carry data to the owner of the name.
        assert_eq!(lab.lookups.load(Ordering::SeqCst), 0);
        lab.assert_nothing_dialled();
        assert!(lab.proxy.contacted().is_empty());
    }

    #[test]
    fn listed_hosts_ignore_case_and_trailing_dot() {
        let lab = lab(only(&["API.Example.com."]), &[PUBLIC]);
        lab.tunnel("api.example.com:443");
        lab.tunnel("Api.EXAMPLE.com.:443");
        assert_eq!(lab.proxy.contacted(), ["api.example.com"]);
        assert_eq!(lab.status("api.example.com..:443"), 400);
    }

    #[test]
    fn refuses_non_public_addresses() {
        let v4 = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ];
        let v6 = [
            "::",
            "::1",
            "::7f00:1",
            "100::1",
            "::ffff:0:a00:1",
            "::ffff:8.8.8.8",
            "64:ff9b::a00:1",
            "64:ff9b::808:808",
            "64:ff9b:1::a00:1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:f5ff:fffe",
            "2001:2::1",
            "2001:10::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "2606:4700::5efe:a00:1",
            "2606:4700::200:5efe:a00:1",
            "3fff::1",
            "4000::1",
            "5f00::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ];
        let mapped = v4.map(|a| format!("::ffff:{a}"));
        let all = v4
            .into_iter()
            .chain(v6)
            .chain(mapped.iter().map(String::as_str));
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        for address in all {
            assert!(!is_public(ip(address)), "{address}");
            let authority = SocketAddr::new(ip(address), 443).to_string();
            assert_eq!(lab.status(&authority), 403, "{authority}");
            assert!(lab.proxy.refused().contains(&authority), "{authority}");
        }
        lab.assert_nothing_dialled();
    }

    #[test]
    fn accepts_public_addresses() {
        for address in [
            PUBLIC,
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
        ] {
            assert!(is_public(ip(address)), "{address}");
        }
    }

    #[test]
    fn refuses_name_resolving_to_private_address() {
        for addresses in [
            &["10.0.0.1"][..],
            &[PUBLIC, "192.168.0.1"],
            &["::1", PUBLIC],
        ] {
            let lab = lab(Hosts::AnyPublic, addresses);
            assert_eq!(lab.status("rebind.example:443"), 403);
            assert_eq!(lab.proxy.refused(), ["rebind.example:443"]);
            assert!(lab.proxy.contacted().is_empty());
            lab.assert_nothing_dialled();
        }
    }

    #[test]
    fn name_without_addresses_is_a_gateway_error() {
        let lab = lab(Hosts::AnyPublic, &[]);
        assert_eq!(lab.status("nothing.example:443"), 502);
        assert!(lab.proxy.contacted().is_empty());
        assert_eq!(lab.proxy.refused(), ["nothing.example:443"]);
    }

    #[test]
    fn tries_the_next_checked_address() {
        let lab = lab(Hosts::AnyPublic, &[UNREACHABLE, PUBLIC]);
        lab.tunnel("example.com:443");
        let dialled = [UNREACHABLE, PUBLIC].map(|a| SocketAddr::new(ip(a), 443));
        assert_eq!(*lab.dialled.lock().unwrap(), dialled);
        assert_eq!(lab.lookups.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn refuses_numeric_forms_of_ipv4() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        for host in [
            "2130706433",
            "127.1",
            "0177.0.0.1",
            "0x7f000001",
            "0x7f.0.0.0x1",
            "127.0.0.0x",
            "1.2.3.4.5",
            "127.0.0.256",
        ] {
            let authority = format!("{host}:443");
            assert_eq!(lab.status(&authority), 403, "{host}");
            assert!(lab.proxy.refused().contains(&authority));
        }
        assert_eq!(lab.status("127.0.0.1.:443"), 403);
        assert_eq!(lab.lookups.load(Ordering::SeqCst), 0);
        lab.assert_nothing_dialled();
    }

    #[test]
    fn silent_address_leaves_time_for_the_next() {
        let limit = Duration::from_millis(600);
        let lab = lab_with(Hosts::AnyPublic, &[SILENT, PUBLIC], limit);
        lab.tunnel("example.com:443");
    }

    #[test]
    fn dialling_has_one_deadline() {
        let limit = Duration::from_millis(400);
        let lab = lab_with(Hosts::AnyPublic, &[SILENT; 8], limit);
        let started = Instant::now();
        assert_eq!(lab.status("example.com:443"), 502);
        assert!(started.elapsed() < limit * 4);
    }

    #[test]
    fn dials_a_bounded_number_of_addresses() {
        let lab = lab(Hosts::AnyPublic, &[UNREACHABLE; 20]);
        assert_eq!(lab.status("example.com:443"), 502);
        assert_eq!(lab.dialled.lock().unwrap().len(), 8);
    }

    #[test]
    fn checks_addresses_beyond_the_dialling_limit() {
        let mut addresses = [PUBLIC; 9];
        addresses[8] = "10.0.0.1";
        let lab = lab(Hosts::AnyPublic, &addresses);
        assert_eq!(lab.status("example.com:443"), 403);
        lab.assert_nothing_dialled();
    }

    #[test]
    fn does_not_connect_to_this_machine() {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let mut addresses = vec!["127.0.0.1"];
        // Linux reaches the whole 127/8 block from 127.0.0.1, so the two ends differ.
        if cfg!(target_os = "linux") {
            addresses.push("127.0.0.2");
        }
        for address in addresses {
            let listener = StdListener::bind((ip(address), 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let error = runtime
                .block_on(connect(listener.local_addr().unwrap()))
                .expect_err(address);
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        }
    }

    #[test]
    fn refuses_non_connect_requests() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        let client =
            lab.send(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com:443\r\n\r\nbody");
        assert_eq!(final_status(client), 405);
        lab.assert_nothing_dialled();
    }

    #[test]
    fn refuses_malformed_requests() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        for authority in [
            "example.com",
            "example.com:",
            ":443",
            "example.com:+443",
            "example.com:65979",
            "user:secret@example.com:443",
            "http://example.com:443/",
            "/",
            "*",
            "user@example.com:443",
            "a..example:443",
            "exa\x1b[2Jmple.com:443",
            "ex\u{e4}mple.com:443",
            "::1:443",
            "[example.com]:443",
            "[::1%lo]:443",
            "example.com:443 extra",
            " example.com:443",
        ] {
            assert_eq!(lab.status(authority), 400, "{authority:?}");
        }
        assert_eq!(
            final_status(lab.send(b"CONNECT \xff\xfe:443 HTTP/1.1\r\n\r\n")),
            400
        );
        assert_eq!(
            final_status(lab.send(b"CONNECT example.com:443 SMTP\r\n\r\n")),
            400
        );
        for header in ["Content-Length: 4", "Transfer-Encoding: chunked"] {
            let request = format!("CONNECT example.com:443 HTTP/1.1\r\n{header}\r\n\r\n");
            assert_eq!(final_status(lab.send(request.as_bytes())), 400, "{header}");
        }
        assert!(lab.proxy.refused().is_empty());
        lab.assert_nothing_dialled();
    }

    #[test]
    fn refuses_oversized_request() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        let start = "CONNECT example.com:443 HTTP/1.1\r\nX: ";
        let request = |size: usize| {
            let padding = "a".repeat(size - start.len() - 4);
            format!("{start}{padding}\r\n\r\n")
        };
        let mut client = lab.open();
        // The proxy may close before everything is written.
        let _ = client.write_all(request(MAX_REQUEST_BYTES + 1).as_bytes());
        assert_eq!(final_status(client), 431);
        lab.assert_nothing_dialled();

        let mut client = lab.send(request(MAX_REQUEST_BYTES).as_bytes());
        assert_eq!(status(&read_head(&mut client)), 200);
    }

    #[test]
    fn drops_slow_requests() {
        let lab = lab_with(Hosts::AnyPublic, &[PUBLIC], Duration::from_millis(200));
        let mut client = lab.open();
        let started = Instant::now();
        // One byte at a time must not extend the deadline.
        while started.elapsed() < Duration::from_secs(5) {
            if client.write_all(b"C").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(started.elapsed() < Duration::from_secs(4));

        assert_closed(&mut lab.open());
    }

    #[test]
    fn production_limits_match_the_design() {
        let network = Network::real();
        assert_eq!(network.port, 443);
        assert_eq!(network.request_timeout, Duration::from_secs(10));
        assert_eq!(network.connect_timeout, Duration::from_secs(10));
        assert_eq!((MAX_REQUEST_BYTES, MAX_CONNECTIONS), (8192, 64));
    }

    #[test]
    fn limits_concurrent_connections() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        let mut held: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| lab.tunnel("example.com:443"))
            .collect();
        assert_closed(&mut lab.open());

        held.pop();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut client = lab.open();
            let _ = client.write_all(b"CONNECT example.com:443 HTTP/1.1\r\n\r\n");
            if matches!(client.read(&mut [0; 1]), Ok(1)) {
                break;
            }
            assert!(Instant::now() < deadline, "slot was not released");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn records_are_bounded() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        {
            let mut state = lab.proxy.policy.state.lock().unwrap();
            for index in 0..MAX_RECORDS {
                state.refused.push(format!("r{index}:443"));
                state.contacted.push(format!("c{index}"));
            }
        }
        assert_eq!(lab.status("example.com:80"), 403);
        assert_eq!(lab.proxy.refused().len(), MAX_RECORDS);
        // An unrecorded contact would make the record incomplete.
        assert_eq!(lab.status("new.example:443"), 403);
        assert_eq!(lab.proxy.contacted().len(), MAX_RECORDS);
        lab.tunnel("c0:443");
    }

    #[test]
    fn drop_closes_tunnels() {
        let lab = lab(Hosts::AnyPublic, &[PUBLIC]);
        let (mut client, mut server) = lab.tunnel("example.com:443");
        let mut idle = lab.open();
        let port = lab.proxy.port();
        drop(lab.proxy);
        assert_closed(&mut client);
        assert_closed(&mut server);
        assert_closed(&mut idle);
        assert!(StdStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }

    /// `getaddrinfo` cannot be cancelled, so neither a timeout nor drop may wait for it.
    fn stuck_lookup(timeout: Duration) -> (Proxy, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, wait_entered) = mpsc::channel();
        let (release, wait_release) = mpsc::channel::<()>();
        let wait_release = Arc::new(Mutex::new(wait_release));
        let proxy = Proxy::start_with(
            Hosts::AnyPublic,
            Network {
                port: 443,
                request_timeout: Duration::from_secs(5),
                connect_timeout: timeout,
                resolve: Box::new(move |_| {
                    let (entered, wait_release) = (entered.clone(), wait_release.clone());
                    Box::pin(async move {
                        let lookup = tokio::task::spawn_blocking(move || {
                            entered.send(()).unwrap();
                            let _ = wait_release.lock().unwrap().recv();
                        });
                        lookup.await.unwrap();
                        Ok(vec![ip(PUBLIC)])
                    })
                }),
                connect: Box::new(|_| panic!("connected after a stuck lookup")),
            },
        )
        .unwrap();
        (proxy, wait_entered, release)
    }

    fn request_to(proxy: &Proxy) -> StdStream {
        let mut client = StdStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\n\r\n")
            .unwrap();
        client
    }

    #[test]
    fn stuck_lookup_times_out() {
        let (proxy, _entered, _release) = stuck_lookup(Duration::from_millis(100));
        assert_eq!(final_status(request_to(&proxy)), 502);
        assert_eq!(proxy.refused(), ["example.com:443"]);
    }

    #[test]
    fn drop_during_a_lookup_does_not_wait() {
        let (proxy, entered, _release) = stuck_lookup(Duration::from_secs(60));
        let mut client = request_to(&proxy);
        entered.recv().unwrap();
        let started = Instant::now();
        drop(proxy);
        assert!(started.elapsed() < Duration::from_secs(4));
        assert_closed(&mut client);
    }
}
