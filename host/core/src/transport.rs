//! QUIC endpoints. Video rides DATAGRAM frames; control/input ride streams.
//!
//! Tuning for real-time: BBR (no loss-driven collapse on Wi-Fi), big datagram buffers, large UDP
//! socket buffers, generous initial window so a keyframe burst isn't throttled, MTU discovery on
//! (loopback/LAN grow past 1200; Tailscale stays ~1200).

use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, EndpointConfig, ServerConfig, TransportConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SOCKET_BUFFER: usize = 8 << 20;

// ring works everywhere without cmake/nasm. rustls deprecates it only for lacking post-quantum
// key exchange; TODO: switch to aws-lc-rs (X25519MLKEM768) once the build tooling is in place.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn transport_config() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.max_idle_timeout(Some(Duration::from_secs(10).try_into().unwrap()));
    t.keep_alive_interval(Some(Duration::from_secs(1)));
    t.datagram_receive_buffer_size(Some(SOCKET_BUFFER));
    t.datagram_send_buffer_size(SOCKET_BUFFER);
    t.initial_rtt(Duration::from_millis(5));
    let mut bbr = quinn::congestion::BbrConfig::default();
    bbr.initial_window(4 << 20);
    t.congestion_controller_factory(Arc::new(bbr));
    Arc::new(t)
}

fn udp_socket(bind: SocketAddr) -> Result<UdpSocket> {
    let domain = if bind.is_ipv6() { socket2::Domain::IPV6 } else { socket2::Domain::IPV4 };
    let s = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    if bind.is_ipv6() {
        // Dual-stack: one socket serves IPv6 and (as v4-mapped) IPv4 peers.
        let _ = s.set_only_v6(false);
    }
    let _ = s.set_send_buffer_size(SOCKET_BUFFER);
    let _ = s.set_recv_buffer_size(SOCKET_BUFFER);
    real_time(&s);
    s.bind(&bind.into())?;
    Ok(s.into())
}

/// Mark the socket's traffic as real-time.
///
/// On iPadOS/iOS this matters a lot: by default the Wi-Fi radio dozes between bursts of traffic
/// and the access point holds packets until its next beacon (~100 ms), so video and audio arrive
/// in bursts (jittery frames, audio underruns, a big jitter buffer). `SO_NET_SERVICE_TYPE` =
/// interactive video tells the system this is a live call-like stream, as FaceTime does: it keeps
/// the radio responsive and tags our upstream packets for the Wi-Fi voice/video queue (WMM).
#[cfg(target_vendor = "apple")]
fn real_time(s: &socket2::Socket) {
    use std::os::fd::AsRawFd;
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    const NET_SERVICE_TYPE_VI: libc::c_int = 3; // interactive video
    let v = NET_SERVICE_TYPE_VI;
    unsafe {
        libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, SO_NET_SERVICE_TYPE, &v as *const _ as *const libc::c_void, std::mem::size_of_val(&v) as libc::socklen_t);
    }
}

#[cfg(not(target_vendor = "apple"))]
fn real_time(s: &socket2::Socket) {
    // DSCP EF (46): Wi-Fi access points put it in the voice queue (WMM). Windows applies it only
    // with a QoS policy, so this is best effort there.
    let _ = s.set_tos(46 << 2);
}

fn endpoint(bind: SocketAddr, server: Option<ServerConfig>) -> Result<Endpoint> {
    let socket = udp_socket(bind).with_context(|| format!("bind {bind}"))?;
    Ok(Endpoint::new(EndpointConfig::default(), server, socket, Arc::new(quinn::TokioRuntime))?)
}

/// SHA-256 of a certificate (shown to the user for pairing; pinned after pairing).
pub fn fingerprint(cert: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, cert).as_ref().try_into().unwrap()
}

pub fn fingerprint_hex(fp: &[u8]) -> String {
    fp.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Server {
    pub endpoint: Endpoint,
    pub cert_fingerprint: [u8; 32],
}

/// Host endpoint with a self-signed certificate. (Persistent identity + pinning arrive with
/// pairing; for now a fresh key per run.)
pub fn server(bind: SocketAddr) -> Result<Server> {
    let ck = rcgen::generate_simple_self_signed(vec!["aether".into()])?;
    let cert = CertificateDer::from(ck.cert.der().to_vec());
    let fp = fingerprint(&cert);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.key_pair.serialize_der()));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![aether_protocol::ALPN.to_vec()];
    let mut cfg = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport_config());
    Ok(Server { endpoint: endpoint(bind, Some(cfg))?, cert_fingerprint: fp })
}

/// Accepts any certificate but records its fingerprint, so a caller can compare it against a
/// pinned value. Used by the test receiver until pairing exists — never by a shipping client.
#[derive(Debug)]
pub struct RecordingVerifier {
    pub seen: Mutex<Option<[u8; 32]>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for RecordingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        *self.seen.lock().unwrap() = Some(fingerprint(end_entity));
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls12NotOffered))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub struct Client {
    pub endpoint: Endpoint,
    pub verifier: Arc<RecordingVerifier>,
}

pub fn client() -> Result<Client> {
    let verifier = Arc::new(RecordingVerifier { seen: Mutex::new(None), provider: provider() });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    tls.alpn_protocols = vec![aether_protocol::ALPN.to_vec()];
    let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport_config());
    // Dual-stack, so the same client reaches Tailscale/LAN hosts over IPv4 or IPv6. Fall back
    // to IPv4-only where IPv6 is disabled.
    let mut ep = endpoint("[::]:0".parse().unwrap(), None).or_else(|_| endpoint("0.0.0.0:0".parse().unwrap(), None))?;
    ep.set_default_client_config(cfg);
    Ok(Client { endpoint: ep, verifier })
}
