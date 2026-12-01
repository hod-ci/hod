//! The job's DNS: answered by the guard, over UDP and TCP.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use hickory_proto::op::{Message, MessageType, ResponseCode};
use hickory_proto::rr::{RData, RecordType};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::State;

/// How long the upstream resolver may take.
const UPSTREAM: Duration = Duration::from_secs(5);

/// The guard's DNS sockets.
pub struct Sockets {
    udp: UdpSocket,
    tcp: TcpListener,
}

/// Binds port 53 on the guard's address on the job's network.
pub async fn bind(ip: Ipv4Addr) -> anyhow::Result<Sockets> {
    let udp = UdpSocket::bind((ip, 53)).await.context("DNS over UDP")?;
    let tcp = TcpListener::bind((ip, 53)).await.context("DNS over TCP")?;
    Ok(Sockets { udp, tcp })
}

/// Answers lookups until the guard stops.
pub async fn serve(s: Sockets, state: Arc<State>) {
    let udp = Arc::new(s.udp);
    let tcp_state = state.clone();
    tokio::spawn(async move {
        while let Ok((conn, _)) = s.tcp.accept().await {
            tokio::spawn(tcp(conn, tcp_state.clone()));
        }
    });
    let mut buf = vec![0u8; 4096];
    loop {
        let Ok((n, from)) = udp.recv_from(&mut buf).await else {
            continue;
        };
        let query = buf[..n].to_vec();
        let (udp, state) = (udp.clone(), state.clone());
        tokio::spawn(async move {
            if let Some(answer) = answer(&state, &query).await {
                let _ = udp.send_to(&answer, from).await;
            }
        });
    }
}

/// DNS over TCP: every message in the stream, each with its length.
async fn tcp(mut conn: TcpStream, state: Arc<State>) {
    loop {
        let mut len = [0u8; 2];
        if conn.read_exact(&mut len).await.is_err() {
            return;
        }
        let mut query = vec![0u8; usize::from(u16::from_be_bytes(len))];
        if conn.read_exact(&mut query).await.is_err() {
            return;
        }
        let Some(answer) = answer(&state, &query).await else {
            return;
        };
        let Ok(n) = u16::try_from(answer.len()) else {
            return;
        };
        if conn.write_all(&n.to_be_bytes()).await.is_err() || conn.write_all(&answer).await.is_err()
        {
            return;
        }
    }
}

/// The answer to one query: refused in block mode for a name that isn't
/// allowed, empty for AAAA, otherwise the upstream's, whose addresses are
/// then allowed.
async fn answer(state: &State, query: &[u8]) -> Option<Vec<u8>> {
    let msg = Message::from_vec(query).ok()?;
    // The whole query goes upstream, so every name in it would: only one
    // question, the one checked, is answered.
    if msg.queries.len() != 1 {
        return reply(&msg, ResponseCode::FormErr);
    }
    let q = msg.queries.first()?.clone();
    let name = q.name().to_ascii();
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if state.block && !state.allow.allows(&name) {
        state.log("dns", &name, "", 0, false);
        return reply(&msg, ResponseCode::Refused);
    }
    if q.query_type() == RecordType::AAAA {
        state.log("dns", &name, "", 0, true);
        return reply(&msg, ResponseCode::NoError);
    }
    let Some(upstream) = forward(state.upstream, query).await else {
        return reply(&msg, ResponseCode::ServFail);
    };
    let ips: Vec<Ipv4Addr> = Message::from_vec(&upstream)
        .map(|m| {
            m.answers
                .iter()
                .filter_map(|r| match &r.data {
                    RData::A(a) => Some(a.0),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    state.learn(&name, &ips);
    if state.block
        && let Err(e) = crate::nft::allow(&ips)
    {
        eprintln!("egress-guard: allowing {name}'s addresses: {e:#}");
    }
    state.log("dns", &name, "", 0, true);
    Some(upstream)
}

/// `msg` answered with `code` and no records.
fn reply(msg: &Message, code: ResponseCode) -> Option<Vec<u8>> {
    let mut r = Message::new(msg.metadata.id, MessageType::Response, msg.metadata.op_code);
    r.metadata.recursion_desired = msg.metadata.recursion_desired;
    r.metadata.recursion_available = true;
    r.metadata.response_code = code;
    r.add_queries(msg.queries.iter().cloned());
    r.to_vec().ok()
}

/// The upstream resolver's answer to `query`, over UDP.
async fn forward(upstream: SocketAddr, query: &[u8]) -> Option<Vec<u8>> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    sock.send_to(query, upstream).await.ok()?;
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(UPSTREAM, sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    buf.truncate(n);
    Some(buf)
}
