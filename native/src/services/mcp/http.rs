//! Stateless MCP Streamable HTTP. Each connection carries exactly one request.
use super::*;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    thread,
    time::Duration,
};
const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_HEADER: usize = 16 * 1024;
pub(super) fn serve(
    weak: Weak<Host>,
    g: WorkspaceId,
    listener: TcpListener,
    stop: Arc<AtomicBool>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        if !weak
            .upgrade()
            .is_some_and(|host| host.session.current().as_ref() == Some(&g))
        {
            break;
        }
        workers.retain(|t| !t.is_finished());
        match listener.accept() {
            Ok((mut stream, peer)) => {
                // Windows accepted sockets inherit the listener's nonblocking mode.
                // The worker uses blocking reads with deadlines, including fragmented headers.
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                if workers.len() >= 16 {
                    reply(&mut stream, 503, &Value::Null);
                    continue;
                }
                let (weak, g, stop) = (weak.clone(), g.clone(), stop.clone());
                let spawned = thread::Builder::new()
                    .name("researchos-rpc".into())
                    .stack_size(4 * 1024 * 1024)
                    .spawn(move || {
                        let Some(host) = weak.upgrade() else { return };
                        let (code, body) = process(&host, &g, &mut stream, peer, &stop)
                            .unwrap_or_else(|code| (code, json!({"error":reason(code)})));
                        reply(&mut stream, code, &body)
                    });
                if let Ok(task) = spawned {
                    workers.push(task)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(4))
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}
fn reason(n: u16) -> &'static str {
    match n {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Headers Too Large",
        _ => "Service Unavailable",
    }
}
fn reply(s: &mut TcpStream, status: u16, value: &Value) {
    let body = if status == 202 {
        String::new()
    } else {
        value.to_string()
    };
    let extra = match status {
        401 => "WWW-Authenticate: Bearer\r\n",
        405 => "Allow: POST\r\n",
        _ => "",
    };
    let _=write!(s,"HTTP/1.1 {status} {}\r\n{extra}Content-Type: application/json\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\n\r\n{body}",reason(status),body.len());
}
fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(ip) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v| v.is_loopback()),
        IpAddr::V4(ip) => ip.is_loopback(),
    }
}
fn process(
    host: &Host,
    g: &WorkspaceId,
    s: &mut TcpStream,
    peer: SocketAddr,
    stop: &AtomicBool,
) -> std::result::Result<(u16, Value), u16> {
    let mut bytes = Vec::with_capacity(2048);
    let mut chunk = [0u8; 8192];
    let deadline = Instant::now() + Duration::from_secs(15);
    let end = loop {
        if Instant::now() > deadline {
            return Err(400);
        }
        let n = s.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
            break end + 4;
        }
        if bytes.len() > MAX_HEADER {
            return Err(431);
        }
    };
    if end > MAX_HEADER {
        return Err(431);
    }
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    if !req.parse(&bytes[..end]).map_err(|_| 400u16)?.is_complete() {
        return Err(400);
    }
    if req.path != Some(MCP_PATH) {
        return Err(404);
    }
    if req.method != Some("POST") {
        return Err(405);
    }
    let mut fields = HashMap::new();
    for item in req.headers.iter() {
        let val = std::str::from_utf8(item.value).map_err(|_| 400u16)?.trim();
        if fields.insert(item.name.to_ascii_lowercase(), val).is_some() {
            return Err(400);
        }
    }
    if fields.contains_key("transfer-encoding") {
        return Err(400);
    }
    let receiver = s.local_addr().map_err(|_| 400u16)?;
    let authority = fields.get("host").ok_or(400u16)?;
    let parsed = url::Url::parse(&format!("http://{authority}/")).map_err(|_| 403u16)?;
    let Some(name) = parsed.host_str() else {
        return Err(403);
    };
    let ip = address(name.trim_matches(['[', ']'])).map_err(|_| 403u16)?;
    if authority.contains(['@', '/', '\\', '?', '#'])
        || parsed.port_or_known_default() != Some(receiver.port())
        || (ip != receiver.ip() && !(local(ip) && local(receiver.ip())))
    {
        return Err(403);
    }
    if let Some(origin) = fields.get("origin") {
        let u = url::Url::parse(origin).map_err(|_| 403u16)?;
        if !matches!(u.scheme(), "http" | "https")
            || !u
                .host_str()
                .and_then(|n| address(n.trim_matches(['[', ']'])).ok())
                .is_some_and(local)
        {
            return Err(403);
        }
    }
    if !fields.get("content-type").is_some_and(|v| {
        v.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    }) {
        return Err(415);
    }
    if fields
        .get("mcp-protocol-version")
        .is_some_and(|v| !PROTOCOLS.contains(v))
    {
        return Err(400);
    }
    let len = fields
        .get("content-length")
        .ok_or(411u16)?
        .parse::<usize>()
        .map_err(|_| 400u16)?;
    if len > MAX_BODY {
        return Err(413);
    }
    let principal = if local(peer.ip()) {
        "local".into()
    } else {
        let token = fields
            .get("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(401u16)?;
        host.authenticate(g, token).map_err(|_| 401u16)?
    };
    if bytes.len() > end + len {
        return Err(400);
    }
    while bytes.len() < end + len {
        if Instant::now() > deadline {
            return Err(400);
        }
        let n = s.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 || bytes.len() + n > end + len {
            return Err(400);
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    if stop.load(Ordering::Acquire) || host.session.current().as_ref() != Some(g) {
        return Err(503);
    }
    let request: Value = match serde_json::from_slice(&bytes[end..]) {
        Ok(v) => v,
        Err(_) => {
            return Ok((
                400,
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ))
        }
    };
    let response = host.rpc(g, &principal, &request);
    Ok(if response.is_null() {
        (202, response)
    } else {
        (200, response)
    })
}
pub(super) fn probe(v: &Value) -> bool {
    let Some(port) = v["port"].as_u64() else {
        return false;
    };
    let Ok(mut ip) = address(v["host"].as_str().unwrap_or(MCP_HOST)) else {
        return false;
    };
    if ip.is_unspecified() {
        ip = if ip.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        }
    }
    let addr = SocketAddr::new(ip, port as u16);
    let timeout = Duration::from_secs(2);
    let Ok(mut socket) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = socket.set_read_timeout(Some(timeout));
    let _ = socket.set_write_timeout(Some(timeout));
    let ping = json!({"jsonrpc":"2.0","id":"probe","method":"ping"}).to_string();
    if write!(socket,"POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ping}",ping.len()).is_err(){return false}
    let mut response = String::new();
    socket.take(8192).read_to_string(&mut response).is_ok()
        && response.starts_with("HTTP/1.1 200")
        && response.contains("\"probe\"")
}
