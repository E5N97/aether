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

/// Also the most video quinn will queue for sending; the session keeps far less waiting (it skips
/// frames once ~100 ms is queued), so a keyframe burst is never cut short.
pub const SOCKET_BUFFER: usize = 8 << 20;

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
    t.congestion_controller_factory(Arc::new(crate::pace::PacedConfig::new(bbr)));
    // Room for one file at full speed over a long distance (1.25 MB would cap it at 330 Mbit/s
    // with a 30 ms round trip), with a limit on what one connection can make us hold.
    t.stream_receive_window((16u32 << 20).into());
    t.receive_window((48u32 << 20).into());
    Arc::new(t)
}

fn udp_socket(bind: SocketAddr, live: bool) -> Result<UdpSocket> {
    let domain = if bind.is_ipv6() { socket2::Domain::IPV6 } else { socket2::Domain::IPV4 };
    let s = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    if bind.is_ipv6() {
        // Dual-stack: one socket serves IPv6 and (as v4-mapped) IPv4 peers.
        let _ = s.set_only_v6(false);
    }
    let _ = s.set_send_buffer_size(SOCKET_BUFFER);
    let _ = s.set_recv_buffer_size(SOCKET_BUFFER);
    if live {
        real_time(&s);
    }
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

fn endpoint(bind: SocketAddr, server: Option<ServerConfig>, live: bool) -> Result<Endpoint> {
    let socket = udp_socket(bind, live).with_context(|| format!("bind {bind}"))?;
    Ok(Endpoint::new(EndpointConfig::default(), server, socket, Arc::new(quinn::TokioRuntime))?)
}

/// SHA-256 of some bytes.
pub fn sha256(b: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, b).as_ref().try_into().unwrap()
}

pub fn fingerprint_hex(fp: &[u8]) -> String {
    fp.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse a 64-character hex fingerprint.
pub fn parse_fingerprint(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim();
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// One DER element: (tag, content, the whole element, what follows it).
fn der_next(b: &[u8]) -> Option<(u8, &[u8], &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&l0, mut rest) = rest.split_first()?;
    let len = if l0 < 0x80 {
        l0 as usize
    } else {
        let n = (l0 & 0x7f) as usize;
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |a, &x| (a << 8) | x as usize);
        rest = &rest[n..];
        len
    };
    if rest.len() < len {
        return None;
    }
    let header = b.len() - rest.len();
    Some((tag, &rest[..len], &b[..header + len], &rest[len..]))
}

/// The SubjectPublicKeyInfo of an X.509 certificate (DER), found by walking the TBSCertificate:
/// [0] version, serial, signature algorithm, issuer, validity, subject, then the key.
pub fn cert_spki(cert: &[u8]) -> Option<&[u8]> {
    let (0x30, cert, _, _) = der_next(cert)? else { return None };
    let (0x30, tbs, _, _) = der_next(cert)? else { return None };
    let mut rest = tbs;
    let (tag, _, _, r) = der_next(rest)?;
    if tag == 0xa0 {
        rest = r; // explicit version
    }
    for want in [0x02, 0x30, 0x30, 0x30, 0x30] {
        let (tag, _, _, r) = der_next(rest)?;
        if tag != want {
            return None;
        }
        rest = r;
    }
    let (0x30, _, spki, _) = der_next(rest)? else { return None };
    Some(spki)
}

/// A device's or host's identity fingerprint: SHA-256 of its certificate's public key (SPKI).
/// Unlike a hash of the whole certificate it stays the same when the certificate is re-issued
/// from the same key, which happens on every start.
pub fn cert_fingerprint(cert: &[u8]) -> Option<[u8; 32]> {
    cert_spki(cert).map(sha256)
}

/// The short code both screens show while a device is being paired. Both sides compute it from
/// the two public keys they saw in the handshake, so a matching code means nobody sits between
/// them. Six digits, "123 456".
pub fn pairing_code(host: &[u8; 32], client: &[u8; 32]) -> String {
    let mut b = Vec::with_capacity(14 + 64);
    b.extend_from_slice(b"aether-pair-v1");
    b.extend_from_slice(host);
    b.extend_from_slice(client);
    let d = sha256(&b);
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

/// A long-lived key (PKCS#8 DER, ECDSA P-256) and a self-signed certificate made from it.
/// The host keeps its key in its data directory; a device keeps its own in the Keychain.
pub struct Identity {
    key: Vec<u8>,
    cert: CertificateDer<'static>,
    pub fingerprint: [u8; 32],
}

impl Identity {
    /// A new private key, PKCS#8 DER. Store it; [`Identity::from_pkcs8`] loads it.
    pub fn generate_key() -> Result<Vec<u8>> {
        Ok(rcgen::KeyPair::generate()?.serialize_der())
    }

    pub fn from_pkcs8(key: &[u8], name: &str) -> Result<Identity> {
        let kp = rcgen::KeyPair::try_from(key).context("load key")?;
        let cert = rcgen::CertificateParams::new(vec![name.to_string()])?.self_signed(&kp)?;
        let cert = CertificateDer::from(cert.der().to_vec());
        let fingerprint = cert_fingerprint(&cert).context("certificate without a public key")?;
        Ok(Identity { key: key.to_vec(), cert, fingerprint })
    }

    fn key_der(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }
}

pub struct Server {
    pub endpoint: Endpoint,
    pub cert_fingerprint: [u8; 32],
}

/// Host endpoint. Devices present their own certificate (mutual TLS); it is optional at the TLS
/// level so an unknown or old device can still ask to pair or check that the host is up, and the
/// host decides per connection ([`peer_fingerprint`] against its list of paired devices).
pub fn server(bind: SocketAddr, identity: &Identity) -> Result<Server> {
    let provider = provider();
    let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(DeviceCertVerifier { provider }))
        .with_single_cert(vec![identity.cert.clone()], identity.key_der())?;
    tls.alpn_protocols = vec![aether_protocol::ALPN.to_vec()];
    let mut cfg = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport_config());
    Ok(Server { endpoint: endpoint(bind, Some(cfg), true)?, cert_fingerprint: identity.fingerprint })
}

/// The fingerprint of the certificate the device presented, if any. The TLS handshake has
/// already proved the device holds its key.
pub fn peer_fingerprint(conn: &quinn::Connection) -> Option<[u8; 32]> {
    let any = conn.peer_identity()?;
    let certs = any.downcast_ref::<Vec<CertificateDer<'static>>>()?;
    cert_fingerprint(certs.first()?)
}

/// Accepts any self-signed device certificate whose key signs the handshake: who may connect is
/// decided after the handshake, from the key's fingerprint. Devices have no CA.
#[derive(Debug)]
pub struct DeviceCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::server::danger::ClientCertVerifier for DeviceCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        match cert_fingerprint(end_entity) {
            Some(_) => Ok(rustls::server::danger::ClientCertVerified::assertion()),
            None => Err(rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)),
        }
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

/// The client's check of the host. With a pin (the host's fingerprint saved when it was paired)
/// any other key is refused: [`HostVerifier::mismatch`] then says what was seen. Without one
/// (first connection to a host) any key is accepted and recorded, and the pairing code shown on
/// both screens is what confirms it.
#[derive(Debug)]
pub struct HostVerifier {
    pin: Option<[u8; 32]>,
    pub seen: Mutex<Option<[u8; 32]>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl HostVerifier {
    pub fn new(pin: Option<[u8; 32]>) -> HostVerifier {
        HostVerifier { pin, seen: Mutex::new(None), provider: provider() }
    }

    /// The host presented a key other than the pinned one: that key's fingerprint.
    pub fn mismatch(&self) -> Option<[u8; 32]> {
        let seen = (*self.seen.lock().unwrap())?;
        self.pin.is_some_and(|p| p != seen).then_some(seen)
    }
}

impl rustls::client::danger::ServerCertVerifier for HostVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp = cert_fingerprint(end_entity).ok_or(rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding))?;
        *self.seen.lock().unwrap() = Some(fp);
        match self.pin {
            Some(pin) if pin != fp => Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)),
            _ => Ok(rustls::client::danger::ServerCertVerified::assertion()),
        }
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

/// The host's key is not the one pinned for it: someone else answered at that address, or the
/// host was reinstalled. The device must not connect until the user re-pairs.
#[derive(Debug, Clone)]
pub struct HostKeyChanged {
    pub seen: [u8; 32],
}

impl std::fmt::Display for HostKeyChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the host's identity has changed (it now presents key {}…); not connecting until it is paired again",
            &fingerprint_hex(&self.seen)[..16]
        )
    }
}

impl std::error::Error for HostKeyChanged {}

pub struct Client {
    pub endpoint: Endpoint,
    pub verifier: Arc<HostVerifier>,
}

/// Client endpoint. `identity`: this device's key, presented to the host (no identity: the host
/// treats the device as unpaired). `pin`: the host's fingerprint saved at pairing.
pub fn client(identity: Option<&Identity>, pin: Option<[u8; 32]>) -> Result<Client> {
    client_for(identity, pin, true)
}

/// A client endpoint for files: ordinary traffic, not marked as real-time, so the Wi-Fi puts the
/// picture first.
pub fn file_client(identity: Option<&Identity>, pin: Option<[u8; 32]>) -> Result<Client> {
    client_for(identity, pin, false)
}

fn client_for(identity: Option<&Identity>, pin: Option<[u8; 32]>, live: bool) -> Result<Client> {
    let verifier = Arc::new(HostVerifier::new(pin));
    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone());
    let mut tls = match identity {
        Some(id) => builder.with_client_auth_cert(vec![id.cert.clone()], id.key_der())?,
        None => builder.with_no_client_auth(),
    };
    tls.alpn_protocols = vec![aether_protocol::ALPN.to_vec()];
    let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport_config());
    // Dual-stack, so the same client reaches Tailscale/LAN hosts over IPv4 or IPv6. Fall back
    // to IPv4-only where IPv6 is disabled.
    let mut ep = endpoint("[::]:0".parse().unwrap(), None, live).or_else(|_| endpoint("0.0.0.0:0".parse().unwrap(), None, live))?;
    ep.set_default_client_config(cfg);
    Ok(Client { endpoint: ep, verifier })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;

    fn identity() -> Identity {
        Identity::from_pkcs8(&Identity::generate_key().unwrap(), "test").unwrap()
    }

    #[test]
    fn spki_matches_the_key() {
        let key = Identity::generate_key().unwrap();
        let kp = rcgen::KeyPair::try_from(key.as_slice()).unwrap();
        let id = Identity::from_pkcs8(&key, "aether").unwrap();
        assert_eq!(cert_spki(&id.cert).unwrap(), kp.public_key_der().as_slice());
        assert_eq!(id.fingerprint, sha256(&kp.public_key_der()));
    }

    #[test]
    fn fingerprint_survives_a_new_certificate() {
        let key = Identity::generate_key().unwrap();
        let a = Identity::from_pkcs8(&key, "aether").unwrap();
        let b = Identity::from_pkcs8(&key, "aether").unwrap();
        assert_ne!(a.cert.as_ref(), b.cert.as_ref(), "certificates differ (serial)");
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_ne!(a.fingerprint, identity().fingerprint);
    }

    #[test]
    fn bad_der_is_rejected() {
        assert!(cert_spki(&[]).is_none());
        assert!(cert_spki(&[0x30, 0x82, 0xff]).is_none());
        assert!(cert_spki(&[0x30, 0x03, 0x02, 0x01, 0x00]).is_none());
        let id = identity();
        assert!(cert_spki(&id.cert[..id.cert.len() - 10]).is_none());
        assert!(Identity::from_pkcs8(b"not a key", "x").is_err());
    }

    #[test]
    fn fingerprint_hex_round_trip() {
        let id = identity();
        assert_eq!(parse_fingerprint(&fingerprint_hex(&id.fingerprint)), Some(id.fingerprint));
        assert_eq!(parse_fingerprint("zz"), None);
        assert_eq!(parse_fingerprint(&"g".repeat(64)), None);
    }

    #[test]
    fn pairing_code_is_six_digits_and_order_matters() {
        let (h, c) = (identity().fingerprint, identity().fingerprint);
        let code = pairing_code(&h, &c);
        assert_eq!(code.len(), 7);
        assert!(code.chars().enumerate().all(|(i, ch)| if i == 3 { ch == ' ' } else { ch.is_ascii_digit() }));
        assert_eq!(code, pairing_code(&h, &c));
        assert_ne!(pairing_code(&h, &c), pairing_code(&c, &h));
    }

    fn check(v: &HostVerifier, id: &Identity) -> bool {
        v.verify_server_cert(&id.cert, &[], &ServerName::try_from("aether").unwrap(), &[], UnixTime::now()).is_ok()
    }

    #[test]
    fn host_verifier_without_pin_records() {
        let id = identity();
        let v = HostVerifier::new(None);
        assert!(check(&v, &id));
        assert_eq!(*v.seen.lock().unwrap(), Some(id.fingerprint));
        assert_eq!(v.mismatch(), None);
    }

    #[test]
    fn host_verifier_pin_accepts_same_key_refuses_other() {
        let key = Identity::generate_key().unwrap();
        let host = Identity::from_pkcs8(&key, "aether").unwrap();
        let v = HostVerifier::new(Some(host.fingerprint));
        // Same key, newly issued certificate (as after a host restart): accepted.
        assert!(check(&v, &Identity::from_pkcs8(&key, "aether").unwrap()));
        assert_eq!(v.mismatch(), None);
        let other = identity();
        let v = HostVerifier::new(Some(host.fingerprint));
        assert!(!check(&v, &other));
        assert_eq!(v.mismatch(), Some(other.fingerprint));
    }

    #[test]
    fn device_verifier_needs_a_parsable_cert() {
        use rustls::server::danger::ClientCertVerifier;
        let v = DeviceCertVerifier { provider: provider() };
        assert!(!v.client_auth_mandatory(), "unpaired devices still reach the host");
        assert!(v.verify_client_cert(&identity().cert, &[], UnixTime::now()).is_ok());
        assert!(v.verify_client_cert(&CertificateDer::from(vec![0x30, 0x00]), &[], UnixTime::now()).is_err());
    }

    /// Full handshakes over loopback: the host sees the device's fingerprint; a pinned client
    /// refuses a host with another key.
    #[test]
    fn mutual_tls_over_quic() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let host = identity();
            let device = identity();
            let srv = server("127.0.0.1:0".parse().unwrap(), &host).unwrap();
            let addr = srv.endpoint.local_addr().unwrap();
            let ep = srv.endpoint.clone();
            let accept = tokio::spawn(async move {
                let mut seen = vec![];
                for _ in 0..3 {
                    let Ok(c) = ep.accept().await.unwrap().await else { continue };
                    seen.push(peer_fingerprint(&c));
                }
                seen
            });
            // Paired device with the right pin.
            let c = client(Some(&device), Some(host.fingerprint)).unwrap();
            let conn = c.endpoint.connect(addr, "aether").unwrap().await.unwrap();
            assert_eq!(*c.verifier.seen.lock().unwrap(), Some(host.fingerprint));
            // A device without an identity still connects (it can only ask to pair).
            let c2 = client(None, None).unwrap();
            let conn2 = c2.endpoint.connect(addr, "aether").unwrap().await.unwrap();
            conn.close(0u32.into(), b"");
            conn2.close(0u32.into(), b"");
            // Pinned to another key: refused, and the mismatch is reported.
            let c3 = client(Some(&device), Some(identity().fingerprint)).unwrap();
            assert!(c3.endpoint.connect(addr, "aether").unwrap().await.is_err());
            assert_eq!(c3.verifier.mismatch(), Some(host.fingerprint));
            assert_eq!(accept.await.unwrap(), vec![Some(device.fingerprint), None]);
        });
    }
}
