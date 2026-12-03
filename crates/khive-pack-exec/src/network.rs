//! Registrations that declare `network` (ADR-181 Amendments 13 and 14): the
//! conditions a run of such a row must meet, checked in their decided order
//! after the policy decision, and the host state `exec.identity` reports.
//!
//! This build has no outbound profile. A row that meets every condition, and
//! whose executable matches its digest, is still refused, naming that, so a
//! declaration is never run without network.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde_json::{json, Value};

use crate::sandbox::Resolved;

/// The prefix of a refusal for a condition the host or the decision fails.
pub(crate) const UNHONOURED: &str = "network_unhonoured:";
/// The prefix of a refusal for a stored declaration that is not well formed.
pub(crate) const INVALID: &str = "network_invalid:";

/// The one value `network` takes.
const OUTBOUND: &str = "outbound";

/// The addresses `lo0` carried when the outbound rule set was measured
/// (Amendment 14 item 9). A subset is accepted; any other address is not.
const MEASURED_LOOPBACK: [IpAddr; 3] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
];

/// Whether the row declares network: it carries the key `network`, whatever
/// its value. A row without the key runs exactly as before.
pub(crate) fn declared(properties: Option<&Value>) -> bool {
    properties
        .and_then(Value::as_object)
        .is_some_and(|object| object.contains_key("network"))
}

/// The conditions of Amendment 14 item 5, in order, for a row that declares
/// network and whose decision is `allow`. The first that fails is the
/// refusal. A denied or asked run never reaches this, so it reads neither the
/// host setting, the build nor the loopback addresses.
pub(crate) fn check(
    cfg: &Resolved,
    properties: Option<&Value>,
    source: &str,
    anonymous: bool,
) -> Result<(), String> {
    // 1. The host setting.
    if !host_setting(cfg) {
        return Err(format!(
            "{UNHONOURED} this host does not run registrations that declare network: [exec.network] enabled is off"
        ));
    }
    // 2. The running build is one the outbound profile was measured on.
    let listed = &cfg.network.os_builds;
    match os_build(cfg) {
        Ok(build) if listed.contains(&build) => {}
        Ok(build) => {
            return Err(format!(
                "{UNHONOURED} the running macOS build {build} is not in [exec.network] os_builds {listed:?}"
            ))
        }
        Err(error) => {
            return Err(format!(
                "{UNHONOURED} the running macOS build could not be read ({error}); [exec.network] os_builds is {listed:?}"
            ))
        }
    }
    // 3. The loopback interface carries only measured addresses.
    match loopback_addresses(cfg) {
        Ok(addresses) => {
            if let Some(address) = addresses
                .iter()
                .find(|address| !MEASURED_LOOPBACK.contains(address))
            {
                return Err(format!(
                    "{UNHONOURED} lo0 carries {address}, an address the outbound profile was not measured with"
                ));
            }
        }
        Err(error) => {
            return Err(format!(
                "{UNHONOURED} the addresses of lo0 could not be read ({error})"
            ))
        }
    }
    let properties = properties.and_then(Value::as_object);
    // 4. The stored declaration has its one value.
    let network = properties.and_then(|object| object.get("network"));
    if network.and_then(Value::as_str) != Some(OUTBOUND) {
        return Err(format!(
            "{INVALID} the stored network is {}, and the only value is \"{OUTBOUND}\"",
            shown(network)
        ));
    }
    // 5. The stored executable digest is the text of a BLAKE3 digest.
    let digest = properties.and_then(|object| object.get("executable_digest"));
    if !digest.and_then(Value::as_str).is_some_and(is_digest_text) {
        return Err(format!(
            "{INVALID} the stored executable_digest is {}, not 64 lowercase hexadecimal characters",
            shown(digest)
        ));
    }
    // 6. A grant pinned to the row decided the run.
    if source != "grant" {
        return Err(format!(
            "{UNHONOURED} the run is allowed from {source}, and network is opened only by a grant pinned to the row"
        ));
    }
    // 7. The caller is named.
    if anonymous {
        return Err(format!(
            "{UNHONOURED} the caller is anonymous, and network is opened only for a named caller"
        ));
    }
    Ok(())
}

/// The refusal of a run that meets every condition and whose executable
/// matches its digest. The outbound profile arrives in a later build; until
/// then the row is refused rather than run without network.
pub(crate) fn interim_refusal() -> String {
    format!(
        "{UNHONOURED} the outbound profile is not in this build, so a registration that declares network is not run"
    )
}

fn shown(value: Option<&Value>) -> String {
    value.map_or_else(|| "absent".to_string(), Value::to_string)
}

/// Exactly 64 characters, each `0-9` or `a-f`. The stored text is checked,
/// never a decoded form, so the uppercase spelling of a digest fails.
fn is_digest_text(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// What `exec.identity` reports about this host's networked runs, read now.
pub(crate) fn identity(cfg: &Resolved) -> Value {
    let build = os_build(cfg).ok();
    let listed = build
        .as_ref()
        .is_some_and(|build| cfg.network.os_builds.contains(build));
    let (addresses, measured) = match loopback_addresses(cfg) {
        Ok(addresses) => {
            let measured = addresses
                .iter()
                .all(|address| MEASURED_LOOPBACK.contains(address));
            (
                json!(addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()),
                json!(measured),
            )
        }
        Err(_) => (Value::Null, json!(false)),
    };
    json!({
        "network_enabled": cfg.network.enabled,
        "network_os_builds": cfg.network.os_builds,
        "os_build": build,
        "network_os_build_listed": listed,
        "network_loopback_addresses": addresses,
        "network_loopback_measured": measured,
    })
}

// ── host readers ─────────────────────────────────────────────────────────────

fn host_setting(cfg: &Resolved) -> bool {
    #[cfg(test)]
    if let Some(seam) = seams::find(cfg) {
        seam.setting_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    cfg.network.enabled
}

fn os_build(cfg: &Resolved) -> Result<String, String> {
    #[cfg(test)]
    if let Some(seam) = seams::find(cfg) {
        seam.build_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(build) = seam.build.lock().unwrap().clone() {
            return build;
        }
    }
    #[cfg(not(test))]
    let _ = cfg;
    read_os_build()
}

fn loopback_addresses(cfg: &Resolved) -> Result<Vec<IpAddr>, String> {
    #[cfg(test)]
    if let Some(seam) = seams::find(cfg) {
        seam.loopback_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(addresses) = seam.loopback.lock().unwrap().clone() {
            return addresses;
        }
    }
    #[cfg(not(test))]
    let _ = cfg;
    read_loopback_addresses()
}

/// `sysctl kern.osversion`, the build identifier the host runs.
#[cfg(target_os = "macos")]
fn read_os_build() -> Result<String, String> {
    let name = c"kern.osversion";
    let mut size: libc::size_t = 0;
    // SAFETY: a null buffer asks only for the value's length, written to `size`.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return Err(format!(
            "sysctl kern.osversion: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut buffer = vec![0_u8; size];
    // SAFETY: the buffer is valid for `size` bytes, and sysctl writes at most
    // that many and stores the count it wrote back into `size`.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(format!(
            "sysctl kern.osversion: {}",
            std::io::Error::last_os_error()
        ));
    }
    buffer.truncate(size);
    while buffer.last() == Some(&0) {
        buffer.pop();
    }
    String::from_utf8(buffer).map_err(|_| "kern.osversion is not UTF-8".to_string())
}

#[cfg(not(target_os = "macos"))]
fn read_os_build() -> Result<String, String> {
    Err(format!("no kern.osversion on {}", std::env::consts::OS))
}

/// The addresses `lo0` carries now (`getifaddrs`).
#[cfg(unix)]
fn read_loopback_addresses() -> Result<Vec<IpAddr>, String> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs writes the head of a list this function frees below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(format!("getifaddrs: {}", std::io::Error::last_os_error()));
    }
    let mut addresses = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a node of the list getifaddrs returned, and the
        // list is freed only after this loop.
        let entry = unsafe { &*cursor };
        cursor = entry.ifa_next;
        if entry.ifa_name.is_null() || entry.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated string the list owns.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) };
        if name.to_bytes() != b"lo0" {
            continue;
        }
        // SAFETY: `ifa_addr` points at a socket address whose family field
        // names its layout; each arm reads only the layout its family names.
        match i32::from(unsafe { (*entry.ifa_addr).sa_family }) {
            libc::AF_INET => {
                let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                addresses.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                    address.sin_addr.s_addr,
                ))));
            }
            libc::AF_INET6 => {
                let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in6>() };
                addresses.push(IpAddr::V6(without_embedded_scope(Ipv6Addr::from(
                    address.sin6_addr.s6_addr,
                ))));
            }
            _ => {}
        }
    }
    // SAFETY: `head` is the list getifaddrs returned, freed once.
    unsafe { libc::freeifaddrs(head) };
    Ok(addresses)
}

#[cfg(not(unix))]
fn read_loopback_addresses() -> Result<Vec<IpAddr>, String> {
    Err(format!("no lo0 on {}", std::env::consts::OS))
}

/// The BSD kernel reports a link-local address with its interface index in
/// the second 16-bit group (`fe80:1::1` for `fe80::1%lo0`); the address the
/// scope names is the one with that group cleared.
fn without_embedded_scope(address: Ipv6Addr) -> Ipv6Addr {
    let mut segments = address.segments();
    if segments[0] & 0xffc0 == 0xfe80 {
        segments[1] = 0;
    }
    Ipv6Addr::from(segments)
}

#[cfg(test)]
pub(crate) mod seams {
    //! Test seams keyed by the exec root: a fixed build or loopback list in
    //! place of the host's, and a count of each reader's calls.

    use std::net::IpAddr;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    use crate::sandbox::Resolved;

    #[derive(Default)]
    pub(crate) struct Seam {
        pub(crate) build: Mutex<Option<Result<String, String>>>,
        pub(crate) loopback: Mutex<Option<Result<Vec<IpAddr>, String>>>,
        pub(crate) setting_reads: AtomicUsize,
        pub(crate) build_reads: AtomicUsize,
        pub(crate) loopback_reads: AtomicUsize,
    }

    static SEAMS: Mutex<Vec<(PathBuf, Arc<Seam>)>> = Mutex::new(Vec::new());

    /// Install a seam for the runtime whose exec root is `root`.
    pub(crate) fn install(root: PathBuf) -> Arc<Seam> {
        let seam = Arc::new(Seam::default());
        SEAMS.lock().unwrap().push((root, Arc::clone(&seam)));
        seam
    }

    pub(super) fn find(cfg: &Resolved) -> Option<Arc<Seam>> {
        SEAMS
            .lock()
            .unwrap()
            .iter()
            .find(|(root, _)| *root == cfg.root)
            .map(|(_, seam)| Arc::clone(seam))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_text_is_exactly_64_lowercase_hexadecimal_characters() {
        let digest = "0123456789abcdef".repeat(4);
        assert!(is_digest_text(&digest));
        assert!(!is_digest_text(&digest.to_uppercase()));
        assert!(!is_digest_text(&digest[..63]));
        assert!(!is_digest_text(&format!("{digest}0")));
        assert!(!is_digest_text(&format!("{}g", &digest[..63])));
    }

    #[test]
    fn an_embedded_link_local_scope_is_cleared_and_nothing_else_is() {
        let embedded = Ipv6Addr::new(0xfe80, 1, 0, 0, 0, 0, 0, 1);
        assert_eq!(
            without_embedded_scope(embedded),
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)
        );
        let global = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
        assert_eq!(without_embedded_scope(global), global);
        assert_eq!(
            without_embedded_scope(Ipv6Addr::LOCALHOST),
            Ipv6Addr::LOCALHOST
        );
    }

    /// The host's own state, printed for the record: the build `kern.osversion`
    /// names and the addresses `lo0` carries.
    #[cfg(target_os = "macos")]
    #[test]
    fn this_host_reports_a_build_and_its_loopback_addresses() {
        let build = read_os_build().expect("kern.osversion");
        assert!(
            khive_runtime::engine_config::is_macos_build(&build),
            "{build}"
        );
        let addresses = read_loopback_addresses().expect("getifaddrs");
        assert!(
            addresses.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)),
            "{addresses:?}"
        );
        println!("os_build {build} lo0 {addresses:?}");
    }
}
