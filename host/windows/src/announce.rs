//! Tells devices on the local network that this PC runs Aether (Bonjour / DNS-SD through Windows'
//! own mDNS responder), so they can offer it without anyone typing an address. Only the PC's name,
//! system and local addresses: a device still has to be approved here before it can connect.

use std::sync::Mutex;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::NetworkManagement::Dns::*;

struct Announced(DNS_SERVICE_REGISTER_REQUEST);
// The request points at one instance, which only this module touches (under the lock).
unsafe impl Send for Announced {}

static NOW: Mutex<Option<Announced>> = Mutex::new(None);

unsafe extern "system" fn done(status: u32, _ctx: *const core::ffi::c_void, instance: *const DNS_SERVICE_INSTANCE) {
    if status != 0 {
        eprintln!("network: devices won't find this PC by themselves (mDNS error {status})");
    }
    if !instance.is_null() {
        DnsServiceFreeInstance(instance);
    }
}

/// Announce `name` on `port`, replacing what was announced before. `addresses`: comma-separated.
pub fn set(name: &str, port: u16, addresses: &str) {
    let mut now = NOW.lock().unwrap();
    withdraw(&mut now);
    let service = HSTRING::from(format!("{}._aether._udp.local", name.replace('.', "-")));
    let computer = HSTRING::from(format!("{}.local", name.replace('.', "-")));
    let keys = [HSTRING::from("os"), HSTRING::from("a")];
    let values = [HSTRING::from("Windows"), HSTRING::from(addresses)];
    let k = keys.each_ref().map(|s| PCWSTR(s.as_ptr()));
    let v = values.each_ref().map(|s| PCWSTR(s.as_ptr()));
    unsafe {
        let instance = DnsServiceConstructInstance(&service, &computer, None, None, port, 0, 0, k.len() as u32, k.as_ptr(), v.as_ptr());
        if instance.is_null() {
            return;
        }
        let request = DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            pServiceInstance: instance,
            pRegisterCompletionCallback: Some(done),
            ..Default::default()
        };
        let a = Announced(request);
        const PENDING: u32 = 9506; // DNS_REQUEST_PENDING: the answer comes to `done`
        let r = DnsServiceRegister(&a.0, None);
        if r != PENDING && r != 0 {
            eprintln!("network: devices won't find this PC by themselves (mDNS error {r})");
            DnsServiceFreeInstance(instance);
            return;
        }
        *now = Some(a);
    }
}

pub fn stop() {
    withdraw(&mut NOW.lock().unwrap());
}

/// The instance itself is left to Windows, which reads it after this returns: a few hundred
/// bytes, and only when the network changes.
fn withdraw(now: &mut Option<Announced>) {
    if let Some(a) = now.take() {
        unsafe { DnsServiceDeRegister(&a.0, None) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "announces a test computer on the local network for 12 s"]
    fn is_heard() {
        super::set("Aether Test PC", 19777, "192.0.2.9:19777");
        std::thread::sleep(std::time::Duration::from_secs(12));
        super::stop();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
