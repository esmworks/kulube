//! A machine's network card on Windows: an endpoint on kulube's own network of the Host Networking Service. The network
//! shares the host's internet connection (NAT) and answers name queries at its gateway; nothing reaches the machines
//! from outside. It is not kept across a restart of Windows and is made again when a machine first needs it. The
//! service gives each endpoint its address but runs no DHCP server, so the address reaches the guest on the kernel
//! command line instead.

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::ffi::c_void;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::System::HostComputeNetwork::{
    HcnCloseEndpoint, HcnCloseNetwork, HcnCreateEndpoint, HcnCreateNetwork, HcnDeleteEndpoint, HcnOpenNetwork,
    HcnQueryEndpointProperties,
};
use windows::core::{GUID, HSTRING, PWSTR};

/// kulube's network: one, the same on every computer, so that a machine finds the one another machine made.
const NETWORK: GUID = GUID::from_u128(0x6b756c75_6265_4e65_8000_000000000001);

/// Shared with the host's connection (ICS), its own switch, names answered at the gateway (1), and gone at a restart
/// (8), as WSL makes its network.
const NETWORK_FLAGS: u32 = 1 | 8;
/// A subnet few home and office networks use; when it is taken, the service picks one.
const SUBNET: &str = "172.29.208.0/24";
const GATEWAY: &str = "172.29.208.1";

pub struct Endpoint {
    id: GUID,
    pub mac: String,
    ip: String,
    prefix: u8,
    gateway: String,
    dns: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Properties {
    mac_address: String,
    #[serde(default)]
    ip_configurations: Vec<IpConfiguration>,
    #[serde(default)]
    routes: Vec<Route>,
    #[serde(default)]
    dns: Option<Dns>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct IpConfiguration {
    ip_address: String,
    prefix_length: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Route {
    next_hop: String,
    destination_prefix: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Dns {
    #[serde(default)]
    server_list: Vec<String>,
}

impl Endpoint {
    /// A new endpoint on kulube's network, the network made first when it is not there.
    pub fn create() -> Result<Endpoint> {
        let network = open_or_make_network()?;
        let id = new_guid()?;
        let settings = serde_json::json!({
            "SchemaVersion": { "Major": 2, "Minor": 0 },
            "HostComputeNetwork": format!("{NETWORK:?}"),
        });
        let mut handle: *mut c_void = std::ptr::null_mut();
        let mut error = PWSTR::null();
        let made = unsafe {
            HcnCreateEndpoint(network, &id, &HSTRING::from(settings.to_string()), &mut handle, Some(&mut error))
        };
        let why = take(error);
        unsafe { HcnCloseNetwork(network).ok() };
        made.map_err(|e| anyhow!("the network card was not made: {} {why}", super::hcs::told(&e)))?;
        let mut text = PWSTR::null();
        let query = HSTRING::from(r#"{"SchemaVersion":{"Major":2,"Minor":0}}"#);
        let read = unsafe { HcnQueryEndpointProperties(handle, &query, &mut text, None) };
        unsafe { HcnCloseEndpoint(handle).ok() };
        let text = take(text);
        // From here the endpoint exists: dropping it on a failure below deletes it again.
        let mut endpoint =
            Endpoint { id, mac: String::new(), ip: String::new(), prefix: 0, gateway: String::new(), dns: vec![] };
        read.map_err(|e| anyhow!("the network card's address was not read: {}", e.message()))?;
        let properties: Properties =
            serde_json::from_str(&text).context("the network card's address is not readable")?;
        let address = properties.ip_configurations.first().context("the network card has no address")?;
        endpoint.gateway = properties
            .routes
            .iter()
            .find(|r| r.destination_prefix == "0.0.0.0/0")
            .map(|r| r.next_hop.clone())
            .context("the network has no gateway")?;
        endpoint.ip = address.ip_address.clone();
        endpoint.prefix = address.prefix_length;
        endpoint.dns = properties.dns.map(|d| d.server_list).unwrap_or_default();
        endpoint.mac = properties.mac_address;
        Ok(endpoint)
    }

    /// The endpoint's id, as the machine's settings name it.
    pub fn id(&self) -> String {
        format!("{:?}", self.id)
    }

    /// The kernel's `ip=` setting that gives the guest this endpoint's address, gateway and name servers.
    pub fn kernel_setting(&self) -> String {
        let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix)).unwrap_or(0);
        let mask = std::net::Ipv4Addr::from(mask);
        let dns = self.dns.iter().take(2).cloned().collect::<Vec<_>>().join(":");
        let dns = if dns.is_empty() { self.gateway.clone() } else { dns };
        format!("ip={}::{}:{mask}::eth0:off:{dns}", self.ip, self.gateway)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = unsafe { HcnDeleteEndpoint(&self.id, None) };
    }
}

fn open_or_make_network() -> Result<*mut c_void> {
    if let Some(network) = open_network() {
        return Ok(network);
    }
    let with_subnet = serde_json::json!({
        "Name": "kulube",
        "Type": "ICS",
        "IsolateSwitch": true,
        "Flags": NETWORK_FLAGS,
        "Subnets": [{ "GatewayAddress": GATEWAY, "AddressPrefix": SUBNET, "IpSubnets": [{ "IpAddressPrefix": SUBNET }] }],
    });
    let any_subnet =
        serde_json::json!({ "Name": "kulube", "Type": "ICS", "IsolateSwitch": true, "Flags": NETWORK_FLAGS });
    let mut why = String::new();
    for settings in [with_subnet, any_subnet] {
        let mut network: *mut c_void = std::ptr::null_mut();
        let mut error = PWSTR::null();
        let made =
            unsafe { HcnCreateNetwork(&NETWORK, &HSTRING::from(settings.to_string()), &mut network, Some(&mut error)) };
        let detail = take(error);
        match made {
            Ok(()) => return Ok(network),
            Err(e) => why = format!("{} {detail}", super::hcs::told(&e)).trim().to_string(),
        }
        // Another machine may have made it in the meantime.
        if let Some(network) = open_network() {
            return Ok(network);
        }
    }
    bail!("kulube's network could not be made: {why}")
}

fn open_network() -> Option<*mut c_void> {
    let mut network: *mut c_void = std::ptr::null_mut();
    unsafe { HcnOpenNetwork(&NETWORK, &mut network, None) }.ok().map(|_| network)
}

fn new_guid() -> Result<GUID> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("the system gave no random bytes: {e}"))?;
    Ok(GUID::from_u128(u128::from_be_bytes(bytes)))
}

/// The text of a string the service allocated, which is then freed.
pub fn take(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    let value = unsafe { text.to_string() }.unwrap_or_default();
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    value
}
