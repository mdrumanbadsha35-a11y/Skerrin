//! The Wi-Fi network's name and the mobile hotspot.

use windows::Networking::Connectivity::{ConnectionProfile, NetworkConnectivityLevel, NetworkInformation};
use windows::Win32::NetworkManagement::IpHelper::{ConvertInterfaceGuidToLuid, GetIfEntry2, MIB_IF_ROW2};
use windows::core::GUID;
use windows::Networking::NetworkOperators::{
    NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationStatus, TetheringOperationalState,
};

/// What carries a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Wifi,
    Cable,
    /// A VPN or another program's network: nothing one could plug in.
    Virtual,
}

/// Which of `links` (what carries it; 0: no connection, 1: local, 2: internet)
/// this PC hangs on. The first is the one Windows names. That can be a VPN,
/// which stays up without any network: then what lies under it counts.
fn carrier(links: &[(Link, u8)]) -> Option<usize> {
    let (kind, level) = *links.first()?;
    if level == 0 {
        return None;
    }
    if kind != Link::Virtual {
        return Some(0);
    }
    let under = (1..links.len()).filter(|i| links[*i].0 != Link::Virtual && links[*i].1 > 0).max_by_key(|i| (links[*i].1, links[*i].0 == Link::Cable));
    // With internet but nothing under it, as behind another program's switch.
    under.or((level == 2).then_some(0))
}

fn link_of(p: &ConnectionProfile) -> (Link, u8) {
    let level = match p.GetNetworkConnectivityLevel() {
        Ok(NetworkConnectivityLevel::None) => 0,
        Ok(NetworkConnectivityLevel::InternetAccess) => 2,
        _ => 1,
    };
    let kind = if p.IsWlanConnectionProfile().unwrap_or(false) {
        Link::Wifi
    } else if p.NetworkAdapter().and_then(|a| a.NetworkAdapterId()).is_ok_and(|id| !is_hardware(&id)) {
        Link::Virtual
    } else {
        Link::Cable
    };
    (kind, level)
}

/// Whether an adapter is a thing; one that can't be asked counts as one.
fn is_hardware(id: &GUID) -> bool {
    let mut row = MIB_IF_ROW2::default();
    unsafe {
        if ConvertInterfaceGuidToLuid(id, &mut row.InterfaceLuid).is_err() || GetIfEntry2(&mut row).is_err() {
            return true;
        }
    }
    // HardwareInterface is the first of its flags.
    row.InterfaceAndOperStatusFlags._bitfield & 1 != 0
}

/// The connection this PC hangs on, never a VPN over it.
pub fn connection() -> Option<(Link, ConnectionProfile)> {
    let mut all = vec![internet()?];
    let first = link_of(&all[0]);
    let mut links = vec![first];
    if first.0 == Link::Virtual
        && let Ok(more) = NetworkInformation::GetConnectionProfiles()
    {
        for p in more {
            links.push(link_of(&p));
            all.push(p);
        }
    }
    let i = carrier(&links)?;
    // Something without a thing under it, but with internet, is shown as a cable.
    let kind = if links[i].0 == Link::Virtual { Link::Cable } else { links[i].0 };
    Some((kind, all.swap_remove(i)))
}

fn internet() -> Option<ConnectionProfile> {
    NetworkInformation::GetInternetConnectionProfile().ok()
}

/// The connected Wi-Fi network, shown under the Wi-Fi tile like Windows does.
pub fn wifi_name() -> Option<String> {
    let (Link::Wifi, p) = connection()? else { return None };
    p.ProfileName().ok().map(|s| s.to_string_lossy()).filter(|s| !s.is_empty())
}

fn tethering() -> Option<NetworkOperatorTetheringManager> {
    let p = internet()?;
    let cap = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&p).ok()?;
    if cap != TetheringCapability::Enabled {
        return None;
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&p).ok()
}

/// None when this PC (or its current connection) can't share a hotspot.
pub fn hotspot() -> Option<bool> {
    Some(tethering()?.TetheringOperationalState().ok()? == TetheringOperationalState::On)
}

pub fn set_hotspot(on: bool) -> Result<(), String> {
    let m = tethering().ok_or_else(|| k!("Mobile hotspot isn't available on this connection").to_string())?;
    let op = if on { m.StartTetheringAsync() } else { m.StopTetheringAsync() };
    let r = op.and_then(|op| op.join()).map_err(|e| e.message().to_string())?;
    match r.Status() {
        Ok(TetheringOperationStatus::Success) => Ok(()),
        _ => Err(k!("Windows didn't change the mobile hotspot").into()),
    }
}

const MIRACAST_PROTOCOL: &str = "{0407d24e-53de-4c9a-9ba1-9ced54641188}";

/// Wireless displays Windows has found for casting.
pub fn cast_targets() -> Vec<String> {
    let aqs = format!("System.Devices.Aep.ProtocolId:=\"{MIRACAST_PROTOCOL}\"");
    let mut names: Vec<String> = super::bluetooth::aep_find(&aqs, &[])
        .iter()
        .filter_map(|d| d.Name().ok().map(|n| n.to_string_lossy()))
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use Link::*;

    #[test]
    fn a_vpn_without_a_network_under_it_is_no_connection() {
        // As on a laptop with Tailscale, its cable out and Wi-Fi on none.
        assert_eq!(carrier(&[(Virtual, 1), (Virtual, 1), (Wifi, 0), (Wifi, 0), (Cable, 0)]), None);
        assert_eq!(carrier(&[(Virtual, 1), (Virtual, 1), (Wifi, 2)]), Some(2));
        assert_eq!(carrier(&[(Virtual, 2), (Wifi, 1), (Cable, 1)]), Some(2));
    }

    #[test]
    fn a_real_connection_is_taken_as_windows_names_it() {
        assert_eq!(carrier(&[]), None);
        assert_eq!(carrier(&[(Cable, 0)]), None);
        assert_eq!(carrier(&[(Cable, 1)]), Some(0));
        assert_eq!(carrier(&[(Wifi, 2)]), Some(0));
        // Behind a virtual switch the cable itself has no connection of its own.
        assert_eq!(carrier(&[(Virtual, 2), (Virtual, 1)]), Some(0));
    }

    #[test]
    #[ignore = "reads this PC's connection; kinds only, no names"]
    fn live_what_this_pc_hangs_on() {
        let all: Vec<_> = NetworkInformation::GetConnectionProfiles().unwrap().into_iter().map(|p| link_of(&p)).filter(|l| l.1 > 0).collect();
        println!("{:?}, of {all:?}", connection().map(|c| c.0));
    }
}
