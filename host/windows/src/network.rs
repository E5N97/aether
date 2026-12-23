//! Is the local network marked Public? The host's firewall rule covers private networks only (see
//! [`crate::service`]), so on a public one devices get through over Tailscale and no other way.
//! Windows marks every new network Public until the user says otherwise.

use windows::core::GUID;
use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::NetworkManagement::IpHelper::{ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToAlias};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager, NLM_NETWORK_CATEGORY_PUBLIC};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

/// The adapter's name as Windows shows it ("Ethernet", "Wi-Fi").
fn alias(adapter: &GUID) -> Option<String> {
    let mut luid = NET_LUID_LH::default();
    let mut name = [0u16; 257];
    unsafe {
        if ConvertInterfaceGuidToLuid(adapter, &mut luid) != WIN32_ERROR(0) || ConvertInterfaceLuidToAlias(&luid, &mut name) != WIN32_ERROR(0) {
            return None;
        }
    }
    let n = name.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&name[..n]))
}

/// Connected adapters and whether their network is public.
fn connected() -> windows::core::Result<Vec<(String, bool)>> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let list = || -> windows::core::Result<Vec<(String, bool)>> {
            let manager: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
            let all = manager.GetNetworkConnections()?;
            let mut out = Vec::new();
            loop {
                let mut one = [None];
                // Ends with S_FALSE and nothing.
                all.Next(&mut one, None)?;
                let [Some(c)] = one else { break };
                // One that goes away meanwhile is no reason to miss the others.
                let (Ok(id), Ok(category)) = (c.GetAdapterId(), c.GetNetwork().and_then(|n| n.GetCategory())) else { continue };
                if let Some(name) = alias(&id) {
                    out.push((name, category == NLM_NETWORK_CATEGORY_PUBLIC));
                }
            }
            Ok(out)
        };
        let r = list();
        if com {
            CoUninitialize();
        }
        r
    }
}

/// Of the adapters `lan` (those devices could use), the ones on a network marked Public.
pub fn public(lan: &[String]) -> Vec<String> {
    match connected() {
        Ok(all) => pick(all, lan),
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("network: can't tell public from private networks: {e}"));
            Vec::new()
        }
    }
}

fn pick(all: Vec<(String, bool)>, lan: &[String]) -> Vec<String> {
    let mut v: Vec<String> = all.into_iter().filter(|(name, public)| *public && lan.contains(name)).map(|(name, _)| name).collect();
    v.sort();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_networks_devices_could_use() {
        let all = vec![("WiFi".into(), true), ("Tailscale".into(), true), ("Ethernet".into(), true), ("Ethernet".into(), true), ("Dock".into(), false)];
        let lan = ["Ethernet".to_string(), "WiFi".into(), "Dock".into()];
        assert_eq!(pick(all, &lan), ["Ethernet", "WiFi"]);
        assert!(pick(vec![("Ethernet".into(), false)], &lan).is_empty());
    }

    /// Asks Windows about this PC: `cargo test -p aether-host-windows -- --ignored this_pc --nocapture`
    #[test]
    #[ignore]
    fn this_pcs_networks() {
        let all = connected().unwrap();
        let lan: Vec<String> = aether_host_core::addrs::list().into_iter().map(|a| a.interface).collect();
        eprintln!("connected (public?): {all:?}\nwith an address: {lan:?}");
        assert!(all.iter().any(|(name, _)| lan.contains(name)), "the names must be the same ones");
    }
}
