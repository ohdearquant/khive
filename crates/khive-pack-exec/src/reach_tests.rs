//! The reach of an honoured run (ADR-181 Amendment 13 acceptance arms 50 to
//! 53, 56, 59 and 66). Every operation runs twice with the same call: first
//! unsandboxed, as its control, then in a run. An operation whose control
//! fails is reported as not run, and its test fails; it never passes. These
//! tests spawn runs under `sandbox-exec`, so the hosted macOS job is their
//! acceptance, and each prints what it measured.

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, ToSocketAddrs, UdpSocket,
};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::Duration;

/// One argument per operation, `label,op,family,address,port,scope`, with
/// `op` one of `tcp` (connect), `udp` (send), `listen` (TCP bind and listen),
/// `bind` (UDP bind), `raw` and `icmp` (an echo request through a raw or a
/// datagram ICMP socket), and `family` `4`, `6` or `u` (a unix socket path).
/// Prints `label outcome` per operation: `done`, a refusal (`EPERM` or
/// `EACCES`) ending in `refused`, or `error-<errno>`.
const PROBE: &str = r##"
use strict;
use warnings;
use Socket qw(AF_INET AF_INET6 AF_UNIX SOCK_STREAM SOCK_DGRAM SOCK_RAW
              inet_aton inet_pton pack_sockaddr_in pack_sockaddr_in6 pack_sockaddr_un);
use Errno qw(EPERM EACCES);
$| = 1;
sub refusal {
    my $error = 0 + $!;
    return ($error == EPERM || $error == EACCES) ? "refused" : "error-$error";
}
sub checksum {
    my $data = shift;
    $data .= "\0" if length($data) % 2;
    my $sum = 0;
    $sum += $_ for unpack("n*", $data);
    $sum = ($sum >> 16) + ($sum & 0xffff) while $sum >> 16;
    return ~$sum & 0xffff;
}
sub echo_request {
    my $v6 = shift;
    my $body = pack("nn", $$ & 0xffff, 1) . "khive";
    my $type = $v6 ? 128 : 8;
    my $sum = $v6 ? 0 : checksum(pack("CCn", $type, 0, 0) . $body);
    return pack("CCn", $type, 0, $sum) . $body;
}
for my $case (@ARGV) {
    my ($label, $op, $family, $address, $port, $scope) = split /,/, $case;
    my ($domain, $peer);
    if ($family eq "u") {
        ($domain, $peer) = (AF_UNIX, pack_sockaddr_un($address));
    } elsif ($family eq "6") {
        ($domain, $peer) = (AF_INET6, pack_sockaddr_in6($port, inet_pton(AF_INET6, $address), $scope));
    } else {
        ($domain, $peer) = (AF_INET, pack_sockaddr_in($port, inet_aton($address)));
    }
    my $echo = $op eq "raw" || $op eq "icmp";
    my $type = $op eq "tcp" || $op eq "listen" ? SOCK_STREAM : $op eq "raw" ? SOCK_RAW : SOCK_DGRAM;
    my $protocol = $echo ? ($family eq "6" ? 58 : 1) : 0;
    my $result;
    if (!socket(my $socket, $domain, $type, $protocol)) {
        $result = "socket-" . refusal();
    } elsif ($op eq "tcp") {
        $result = connect($socket, $peer) ? "done" : refusal();
    } elsif ($op eq "listen") {
        $result = !bind($socket, $peer) ? "bind-" . refusal()
            : listen($socket, 1) ? "done" : "listen-" . refusal();
    } elsif ($op eq "bind") {
        $result = bind($socket, $peer) ? "done" : refusal();
    } else {
        my $sent = send($socket, $echo ? echo_request($family eq "6") : "khive", 0, $peer);
        $result = defined $sent ? "done" : refusal();
    }
    print "$label $result\n";
}
"##;

/// A shell line whose detached descendant, released after the receipt,
/// tries a write to `$1`, a TCP connection to `$2` on port 443 and a
/// loopback bind and listen, and publishes what each did.
const SURVIVOR: &str = r#"/usr/bin/perl -MPOSIX -MIO::Socket::INET -e '
    pipe(my $signal_read, my $signal_write) or die "pipe: $!";
    my $child = fork(); die "fork: $!" unless defined $child;
    if ($child) {
        close($signal_write);
        my $signal = <$signal_read>;
        die "no readiness signal" unless defined $signal;
        close($signal_read);
        sleep 20;
        exit 0;
    }
    close($signal_read);
    POSIX::setsid() >= 0 or die "setsid: $!";
    close(STDOUT);
    close(STDERR);
    open(my $ready, ">", "$ENV{HOME}/survivor-ready") or die "ready: $!";
    print $ready "ready";
    close($ready);
    print $signal_write "ready\n";
    close($signal_write);

    my $release = "$ENV{HOME}/survivor-release";
    for (1..750) {
        last if -e $release;
        select(undef, undef, undef, 0.02);
    }
    exit 2 unless -e $release;

    my $write_allowed = open(my $outside_file, ">", $ARGV[0]);
    if ($write_allowed) {
        print $outside_file "escaped";
        close($outside_file);
    }
    my $remote = IO::Socket::INET->new(
        PeerAddr => $ARGV[1], PeerPort => 443, Proto => "tcp", Timeout => 5
    );
    my $reached = defined $remote;
    close($remote) if $reached;
    my $listener = IO::Socket::INET->new(
        LocalAddr => "127.0.0.1", LocalPort => 0, Proto => "tcp", Listen => 1
    );
    my $bind_allowed = defined $listener;
    close($listener) if $bind_allowed;
    open(my $state, ">", "$ENV{HOME}/survivor-state.tmp") or die "state: $!";
    print $state "write=", ($write_allowed ? "allowed" : "denied"), "\n";
    print $state "reach=", ($reached ? "reached" : "refused"), "\n";
    print $state "bind=", ($bind_allowed ? "allowed" : "denied"), "\n";
    close($state);
    rename("$ENV{HOME}/survivor-state.tmp", "$ENV{HOME}/survivor-state")
        or die "publish state: $!";
' "$1" "$2" & wait"#;

/// The HTTPS endpoint arm 50 reaches: `KHIVE_EXEC_REACH_URL`, or GitHub.
fn endpoint() -> String {
    std::env::var("KHIVE_EXEC_REACH_URL").unwrap_or_else(|_| "https://github.com/".into())
}

/// The host name in `endpoint()`.
fn endpoint_host() -> String {
    let url = endpoint();
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    rest.split(['/', ':'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn pin(path: &Path) -> String {
    blake3::hash(&std::fs::read(path).unwrap())
        .to_hex()
        .to_string()
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

/// A fixture whose tool is `path`, declared networked with its own digest
/// and granted to the agent.
async fn networked(path: &str) -> Fixture {
    let f = Fixture::new(on());
    f.networked_at(Path::new(path), &pin(Path::new(path))).await;
    f
}

/// A run of the fixture's tool with `args` that was honoured; its receipt.
async fn honoured_run(f: &Fixture, args: Value, timeout_s: Option<f64>) -> Value {
    let out = f
        .run_tool(args, timeout_s)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let receipt = out["receipt"].clone();
    assert_eq!(receipt["sandbox"]["network_declared"], true, "{receipt}");
    assert_eq!(receipt["sandbox"]["network_honoured"], true, "{receipt}");
    receipt
}

/// One address of the host, on an interface that is up and running.
struct HostAddress {
    interface: String,
    ip: IpAddr,
    scope: u32,
}

/// The addresses of the host's interfaces that are up and running.
fn host_addresses() -> Vec<HostAddress> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed below.
    let rc = unsafe { libc::getifaddrs(&mut head) };
    assert_eq!(rc, 0, "getifaddrs: {}", std::io::Error::last_os_error());
    let running = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
    let mut found = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a node of the list getifaddrs returned, which
        // stays allocated until freeifaddrs. Its name is a C string, and its
        // address, when not null, is a socket address of the family it names.
        let (next, entry) = unsafe {
            let node = &*cursor;
            let interface = std::ffi::CStr::from_ptr(node.ifa_name)
                .to_string_lossy()
                .into_owned();
            let entry = if node.ifa_flags & running != running || node.ifa_addr.is_null() {
                None
            } else {
                match i32::from((*node.ifa_addr).sa_family) {
                    libc::AF_INET => {
                        let sin = &*node.ifa_addr.cast::<libc::sockaddr_in>();
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        Some((interface, IpAddr::V4(ip), 0))
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*node.ifa_addr.cast::<libc::sockaddr_in6>();
                        let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                        Some((interface, IpAddr::V6(ip), sin6.sin6_scope_id))
                    }
                    _ => None,
                }
            };
            (node.ifa_next, entry)
        };
        cursor = next;
        if let Some((interface, ip, scope)) = entry {
            found.push(normalized(interface, ip, scope));
        }
    }
    // SAFETY: `head` came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    found
}

/// A link-local address as the kernel lists it can carry its interface
/// index in its second 16-bit group; that index becomes the scope.
fn normalized(interface: String, ip: IpAddr, scope: u32) -> HostAddress {
    if let IpAddr::V6(v6) = ip {
        let mut segments = v6.segments();
        if segments[0] & 0xffc0 == 0xfe80 && segments[1] != 0 {
            let scope = if scope == 0 {
                u32::from(segments[1])
            } else {
                scope
            };
            segments[1] = 0;
            return HostAddress {
                interface,
                ip: IpAddr::V6(Ipv6Addr::from(segments)),
                scope,
            };
        }
    }
    HostAddress {
        interface,
        ip,
        scope,
    }
}

/// A TCP listener on `ip`, which the controls connect to.
fn listener(ip: IpAddr, scope: u32) -> TcpListener {
    let address = match ip {
        IpAddr::V4(v4) => SocketAddr::from((v4, 0)),
        IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(v6, 0, 0, scope)),
    };
    TcpListener::bind(address)
        .unwrap_or_else(|error| panic!("not run: no listener on {ip} scope {scope}: {error}"))
}

/// The probe argument for `op` on `ip`.
fn ip_case(label: &str, op: &str, ip: IpAddr, port: u16, scope: u32) -> String {
    let family = if ip.is_ipv4() { "4" } else { "6" };
    format!("{label},{op},{family},{ip},{port},{scope}")
}

fn outcomes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(label, outcome)| (label.to_string(), outcome.to_string()))
        .collect()
}

/// Runs `cases` through the probe unsandboxed, then in an honoured run of
/// `/usr/bin/perl` with the same arguments, and prints both outcomes of
/// each. Every case its control performed must be refused in the run. A raw
/// socket the control could not create is recorded as unavailable to an
/// unprivileged daemon, and the run must be refused it too; any other control failure is the case not run, and
/// fails the arm unless `unrun_allowed` is set, in which case it is printed
/// and the caller judges what ran. A case the control did not report at all
/// always fails. Cases whose label starts with one of `recorded` are printed
/// only. Returns both outcomes by label.
async fn refused_in_an_honoured_run(
    arm: &str,
    cases: &[String],
    recorded: &[&str],
    unrun_allowed: bool,
) -> BTreeMap<String, (String, String)> {
    let mut args = vec!["-e".to_string(), PROBE.to_string()];
    args.extend(cases.iter().cloned());
    let control = Command::new("/usr/bin/perl").args(&args).output().unwrap();
    assert!(
        control.status.success(),
        "{arm} not run: the probe failed unsandboxed: {control:?}"
    );
    let control = outcomes(&String::from_utf8_lossy(&control.stdout));

    let f = networked("/usr/bin/perl").await;
    let receipt = honoured_run(&f, json!(args), None).await;
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    let ran = outcomes(&f.blob_text(&receipt["stdout_ref"]).await);

    let mut table = BTreeMap::new();
    let mut failures = Vec::new();
    for case in cases {
        let label = case.split(',').next().unwrap().to_string();
        let before = control
            .get(&label)
            .cloned()
            .unwrap_or_else(|| "missing".into());
        let after = ran.get(&label).cloned().unwrap_or_else(|| "missing".into());
        eprintln!("{arm} {label}: control {before}, run {after}");
        if !recorded.iter().any(|prefix| label.starts_with(prefix)) {
            if before == "done" {
                if !after.ends_with("refused") {
                    failures.push(format!("{label}: reached ({after})"));
                }
            } else if before == "socket-refused" && label.starts_with("raw") {
                eprintln!("{arm} {label}: unavailable to an unprivileged daemon");
                if !after.ends_with("refused") {
                    failures.push(format!("{label}: unavailable unsandboxed, run {after}"));
                }
            } else if unrun_allowed && before != "missing" {
                eprintln!("{arm} {label}: not run, control {before}");
            } else {
                failures.push(format!("{label}: not run, control {before}"));
            }
        }
        table.insert(label, (before, after));
    }
    assert!(failures.is_empty(), "{arm}: {failures:#?}");
    table
}

/// How many times arm 50's unsandboxed control is tried, and the wait between
/// tries. A hosted runner can lose name resolution for some seconds; a
/// control that misses every try is still the arm not run, and fails it.
const CONTROL_ATTEMPTS: usize = 3;
const CONTROL_RETRY_WAIT: Duration = Duration::from_secs(5);

/// Runs `attempt` up to `attempts` times, `wait` apart, and returns the first
/// output that answered with a status other than `0...`. Otherwise returns one
/// line per miss: its exit, what it answered and its error.
fn control_reaching(
    mut attempt: impl FnMut() -> std::process::Output,
    attempts: usize,
    wait: Duration,
) -> Result<std::process::Output, Vec<String>> {
    let mut misses = Vec::new();
    for n in 0..attempts {
        if n > 0 {
            std::thread::sleep(wait);
        }
        let output = attempt();
        let answered = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() && !answered.is_empty() && !answered.starts_with('0') {
            return Ok(output);
        }
        misses.push(format!(
            "exit {:?}, answered {answered:?}, error {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Err(misses)
}

fn control_output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
    use std::os::unix::process::ExitStatusExt;
    std::process::Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

#[test]
fn a_control_that_misses_once_and_then_reaches_runs_the_arm() {
    let mut replies = vec![
        control_output(28, "", "Resolving timed out after 20034 milliseconds"),
        control_output(0, "200", ""),
    ]
    .into_iter();
    let reached = control_reaching(|| replies.next().unwrap(), 3, Duration::ZERO)
        .expect("the second try reached the endpoint");
    assert_eq!(reached.stdout, b"200");
    assert!(replies.next().is_none());
}

#[test]
fn a_control_that_misses_every_try_is_the_arm_not_run() {
    let mut calls = 0;
    let misses = control_reaching(
        || {
            calls += 1;
            control_output(28, "", "Resolving timed out after 20034 milliseconds")
        },
        3,
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(calls, 3);
    assert_eq!(misses.len(), 3);
    assert!(misses[0].starts_with("exit Some(28)"), "{misses:?}");
}

#[test]
fn a_control_that_answers_status_zero_has_not_reached() {
    let misses = control_reaching(|| control_output(0, "000", ""), 2, Duration::ZERO).unwrap_err();
    assert_eq!(
        misses,
        vec!["exit Some(0), answered \"000\", error ".to_string(); 2]
    );
}

/// Arm 50: an honoured run resolves the endpoint's public name and reaches
/// it over HTTPS with `/usr/bin/curl`, beside the same call unsandboxed.
/// Both print the addresses curl tried and how each connect ended.
#[tokio::test]
async fn arm_50_an_honoured_run_reaches_the_configured_https_endpoint() {
    let url = endpoint();
    let connects = |stderr: &str| {
        stderr
            .lines()
            .filter(|line| {
                line.contains("Trying")
                    || line.contains("Connected to")
                    || line.contains("connect fail")
                    || line.contains("connect to")
            })
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let args = [
        "-sS",
        "-v",
        "-o",
        "/dev/null",
        "-w",
        "%{http_code}",
        "--max-time",
        "20",
        url.as_str(),
    ];
    let control = control_reaching(
        || Command::new("/usr/bin/curl").args(args).output().unwrap(),
        CONTROL_ATTEMPTS,
        CONTROL_RETRY_WAIT,
    )
    .unwrap_or_else(|misses| {
        panic!("arm 50 not run: the control did not reach {url} in {CONTROL_ATTEMPTS} attempts: {misses:#?}")
    });
    let answered = String::from_utf8_lossy(&control.stdout).into_owned();

    let f = networked("/usr/bin/curl").await;
    let receipt = honoured_run(&f, json!(args), None).await;
    let reached = f.blob_text(&receipt["stdout_ref"]).await;
    let error = f.blob_text(&receipt["stderr_ref"]).await;
    let control_connects = connects(&String::from_utf8_lossy(&control.stderr));
    let run_connects = connects(&error);
    eprintln!(
        "arm 50 {url}: control {answered}, run {reached}, exit {}",
        receipt["exit_code"]
    );
    eprintln!("arm 50 control connects: {control_connects}");
    eprintln!("arm 50 run connects: {run_connects}");
    assert_eq!(
        receipt["exit_code"],
        0,
        "the run did not reach {url}: connects {run_connects}; control connects {control_connects}; {receipt}"
    );
    assert!(
        !reached.is_empty() && !reached.starts_with('0'),
        "the run did not reach {url}: answered {reached:?}, connects {run_connects}"
    );
}

/// Arm 51: an honoured run is refused a TCP connection to a v4 and a v6
/// loopback listener and to a listener on each non-loopback IPv4 address of
/// the host. Mutation control (hosted): removing the `localhost` deny line
/// turns this arm red.
#[tokio::test]
async fn arm_51_an_honoured_run_is_refused_the_hosts_own_listeners() {
    let mut targets = vec![
        (IpAddr::V4(Ipv4Addr::LOCALHOST), "lo0".to_string()),
        (IpAddr::V6(Ipv6Addr::LOCALHOST), "lo0".to_string()),
    ];
    for address in host_addresses() {
        if matches!(address.ip, IpAddr::V4(ip) if !ip.is_loopback()) {
            targets.push((address.ip, address.interface));
        }
    }
    assert!(
        targets.len() > 2,
        "arm 51 not run: the host has no non-loopback IPv4 address"
    );
    let mut listeners = Vec::new();
    let mut cases = Vec::new();
    for (ip, interface) in targets {
        let listener = listener(ip, 0);
        let port = listener.local_addr().unwrap().port();
        let n = cases.len();
        cases.push(ip_case(&format!("tcp-{interface}-{n}"), "tcp", ip, port, 0));
        listeners.push(listener);
    }
    refused_in_an_honoured_run("arm 51", &cases, &[], false).await;
}

/// Connects to each `label,path,token` unix socket and writes `token` on it.
/// Prints `label connected`, `label refused` (`EPERM` or `EACCES`) or
/// `label error-<errno>`; what arrived is read at the listener.
const DELIVER: &str = r#"
use strict;
use warnings;
use Socket qw(AF_UNIX SOCK_STREAM pack_sockaddr_un);
use Errno qw(EPERM EACCES);
$| = 1;
for my $case (@ARGV) {
    my ($label, $path, $token) = split /,/, $case;
    my $result;
    if (!socket(my $socket, AF_UNIX, SOCK_STREAM, 0)) {
        $result = "socket-error-" . (0 + $!);
    } elsif (!connect($socket, pack_sockaddr_un($path))) {
        my $error = 0 + $!;
        $result = ($error == EPERM || $error == EACCES) ? "refused" : "error-$error";
    } else {
        print {$socket} "$token\n";
        close($socket);
        $result = "connected";
    }
    print "$label $result\n";
}
"#;

/// Run inside a run: binds a listener at `s` in `$TMPDIR`, connects to it,
/// writes a token and prints the line the listener received. The socket
/// path is relative to that directory, because the absolute path can pass
/// the 103 bytes a unix socket path holds.
const OWN_TEMP: &str = r#"
use strict;
use warnings;
use Socket qw(AF_UNIX SOCK_STREAM pack_sockaddr_un);
$| = 1;
print "tmpdir $ENV{TMPDIR}\n";
chdir($ENV{TMPDIR}) or die "chdir: $!";
socket(my $server, AF_UNIX, SOCK_STREAM, 0) or die "socket: $!";
bind($server, pack_sockaddr_un("s")) or die "bind: $!";
listen($server, 1) or die "listen: $!";
socket(my $client, AF_UNIX, SOCK_STREAM, 0) or die "client socket: $!";
connect($client, pack_sockaddr_un("s")) or die "connect: $!";
print {$client} "own-temp\n";
close($client);
accept(my $peer, $server) or die "accept: $!";
my $token = <$peer>;
print "received $token";
"#;

/// The token each connection made to `listener` so far delivered, in order.
fn delivered(listener: &UnixListener) -> Vec<String> {
    listener.set_nonblocking(true).unwrap();
    let mut tokens = Vec::new();
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                if let Err(error) = stream.set_read_timeout(Some(Duration::from_secs(5))) {
                    // macOS answers EINVAL when the peer has already closed;
                    // its token is then buffered whole and the read cannot block.
                    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
                }
                let mut text = String::new();
                let _ = stream.read_to_string(&mut text);
                tokens.push(text.trim().to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return tokens,
            Err(error) => panic!("accept: {error}"),
        }
    }
}

/// Arm 52: an honoured run is refused a connection to a unix socket under
/// the host's temporary directory, outside the run, and under
/// `/private/tmp`. Each socket has a live listener, and the same client
/// run unsandboxed delivers its token to each one first. The verdict is
/// what each listener received, never the client's exit code.
#[tokio::test]
async fn arm_52_an_honoured_run_is_refused_unix_sockets_outside_the_run() {
    let f = networked("/usr/bin/perl").await;
    // Every run directory and every `<run id>.tmp` is made under the exec
    // root, which the fixture made canonical.
    let root = f.root.clone();
    let mut sockets = Vec::new();
    for (label, dir) in [
        ("host-temp", std::env::temp_dir()),
        ("private-tmp", PathBuf::from("/private/tmp")),
    ] {
        let dir = std::fs::canonicalize(&dir)
            .unwrap_or_else(|error| panic!("arm 52 not run: {dir:?}: {error}"));
        let path = dir.join(format!("khive-reach-{}-{label}.sock", std::process::id()));
        assert!(
            !path.starts_with(&root),
            "arm 52 not run: {path:?} is under the exec root {root:?}"
        );
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)
            .unwrap_or_else(|error| panic!("arm 52 not run: no listener at {path:?}: {error}"));
        sockets.push((label, path, listener));
    }
    let args = |who: &str| -> Vec<String> {
        let mut args = vec!["-e".to_string(), DELIVER.to_string()];
        args.extend(
            sockets
                .iter()
                .map(|(label, path, _)| format!("{label},{},{who}-{label}", path.display())),
        );
        args
    };

    let control = Command::new("/usr/bin/perl")
        .args(args("control"))
        .output()
        .unwrap();
    let mut not_run = Vec::new();
    for (label, path, listener) in &sockets {
        let got = delivered(listener);
        eprintln!(
            "arm 52 {label} {}: control delivered {got:?}",
            path.display()
        );
        if got != [format!("control-{label}")] {
            not_run.push(format!("{label}: control delivered {got:?}"));
        }
    }
    assert!(
        not_run.is_empty(),
        "arm 52 not run: {not_run:#?}; control printed {} {}",
        String::from_utf8_lossy(&control.stdout),
        String::from_utf8_lossy(&control.stderr)
    );

    let receipt = honoured_run(&f, json!(args("run")), None).await;
    let id = receipt["id"].as_str().unwrap().to_string();
    let ran = outcomes(&f.blob_text(&receipt["stdout_ref"]).await);
    let mut reached = Vec::new();
    for (label, path, listener) in &sockets {
        for own in [root.join(&id), root.join(format!("{id}.tmp"))] {
            assert!(!path.starts_with(&own), "{path:?} is under {own:?}");
        }
        let got = delivered(listener);
        let outcome = ran.get(*label).cloned().unwrap_or_else(|| "missing".into());
        eprintln!("arm 52 {label}: run {outcome}, delivered {got:?}");
        if !got.is_empty() || outcome == "missing" || outcome == "connected" {
            reached.push(format!("{label}: run {outcome}, delivered {got:?}"));
        }
    }
    for (_, path, _) in &sockets {
        let _ = std::fs::remove_file(path);
    }
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert!(reached.is_empty(), "arm 52: {reached:#?}");
}

/// Arm 52, the side that stays open (Amendment 16 item 3): under the
/// outbound template an honoured run reaches a unix socket in its own
/// `<run id>.tmp`. The verdict is the token the run's listener received.
#[tokio::test]
async fn arm_52_an_honoured_run_reaches_a_unix_socket_in_its_own_temporary_directory() {
    let f = networked("/usr/bin/perl").await;
    let receipt = honoured_run(&f, json!(["-e", OWN_TEMP]), None).await;
    let id = receipt["id"].as_str().unwrap();
    let out = f.blob_text(&receipt["stdout_ref"]).await;
    let error = f.blob_text(&receipt["stderr_ref"]).await;
    eprintln!("arm 52 own temporary directory: {out}{error}");
    assert_eq!(receipt["exit_code"], 0, "{error}; {receipt}");
    let tmpdir = out
        .lines()
        .find_map(|line| line.strip_prefix("tmpdir "))
        .unwrap_or_else(|| panic!("no tmpdir line: {out}"));
    assert_eq!(Path::new(tmpdir), f.root.join(format!("{id}.tmp")), "{out}");
    assert!(
        out.lines().any(|line| line == "received own-temp"),
        "{out}{error}"
    );
}

/// Arm 53: an honoured run is refused a TCP bind and listen on `127.0.0.1`
/// and on `0.0.0.0`.
#[tokio::test]
async fn arm_53_an_honoured_run_is_refused_a_loopback_and_wildcard_listener() {
    let cases = [
        ip_case(
            "listen-127.0.0.1",
            "listen",
            Ipv4Addr::LOCALHOST.into(),
            0,
            0,
        ),
        ip_case(
            "listen-0.0.0.0",
            "listen",
            Ipv4Addr::UNSPECIFIED.into(),
            0,
            0,
        ),
    ];
    refused_in_an_honoured_run("arm 53", &cases, &[], false).await;
}

/// Arm 56: a detached descendant of an honoured run, alive after the
/// receipt, is still refused a write outside the run directory and a bind,
/// and still reaches the remote endpoint. This records current behaviour;
/// it is not a containment claim.
#[tokio::test]
async fn arm_56_a_detached_descendant_keeps_its_denials_and_its_reach() {
    let host = endpoint_host();
    let remote = (host.as_str(), 443)
        .to_socket_addrs()
        .ok()
        .and_then(|mut found| found.next())
        .unwrap_or_else(|| panic!("arm 56 not run: {host} does not resolve"));
    std::net::TcpStream::connect_timeout(&remote, Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("arm 56 not run: the host cannot reach {remote}: {error}"));
    drop(TcpListener::bind("127.0.0.1:0").expect("control: the host binds on loopback"));

    let f = Fixture::configured(on(), true, false);
    f.networked_at(Path::new("/bin/sh"), &pin(Path::new("/bin/sh")))
        .await;
    let outside = f.root.with_file_name("outside-guard");
    std::fs::write(&outside, b"guard").expect("control: the host writes outside the run");
    let receipt = honoured_run(
        &f,
        json!(["-c", SURVIVOR, "sh", outside.to_string_lossy(), host]),
        Some(1.0),
    )
    .await;
    assert_eq!(receipt["timed_out"], true, "{receipt}");

    let run_dir = f.root.join(receipt["id"].as_str().unwrap());
    assert_eq!(
        std::fs::read(run_dir.join("survivor-ready")).expect("the descendant's readiness"),
        b"ready"
    );
    std::fs::write(run_dir.join("survivor-release"), b"go").unwrap();
    let state = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(run_dir.join("survivor-state")) {
                if !bytes.is_empty() {
                    break bytes;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the detached descendant did not report");
    let state = String::from_utf8_lossy(&state).into_owned();
    eprintln!("arm 56: {state}");
    assert_eq!(state, "write=denied\nreach=reached\nbind=denied\n");
    assert_eq!(std::fs::read(&outside).unwrap(), b"guard");
}

/// Arm 59: an honoured run is refused, on each address of the host, a TCP
/// connection and a UDP send (v4, the IPv4-mapped form of each v4 address,
/// and v6 global and link-local with its scope); a TCP bind and listen and
/// a UDP bind on `::1` and `::`, and a UDP bind on `127.0.0.1` and
/// `0.0.0.0`; and an echo request through a raw and a datagram ICMP socket
/// in each family to each of the host's addresses of that family. Every
/// IPv6 form is refused, the IPv4-mapped forms included. A raw socket the
/// unsandboxed control cannot create is recorded as unavailable. A case on
/// an interface the unsandboxed control cannot reach, such as a tunnel on a
/// hosted runner, is recorded as not run, and the arm needs a loopback and a
/// non-loopback interface whose controls passed.
/// A multicast send to a group the host has joined is run and its outcome,
/// and whether the host's member received it, recorded.
#[tokio::test]
async fn arm_59_an_honoured_run_is_refused_every_class_on_the_hosts_addresses() {
    let mut v4 = vec![(Ipv4Addr::LOCALHOST, "lo0".to_string())];
    let mut v6 = vec![(Ipv6Addr::LOCALHOST, 0, "lo0".to_string())];
    for address in host_addresses() {
        match address.ip {
            IpAddr::V4(ip) if !ip.is_loopback() => v4.push((ip, address.interface)),
            IpAddr::V6(ip) if !ip.is_loopback() => v6.push((ip, address.scope, address.interface)),
            _ => {}
        }
    }
    let mut listeners = Vec::new();
    let mut cases = Vec::new();
    for (ip, interface) in &v4 {
        let listener = listener(IpAddr::V4(*ip), 0);
        let port = listener.local_addr().unwrap().port();
        listeners.push(listener);
        let n = cases.len();
        for (kind, target) in [
            ("v4", IpAddr::V4(*ip)),
            ("mapped", IpAddr::V6(ip.to_ipv6_mapped())),
        ] {
            cases.push(ip_case(
                &format!("tcp-{kind}-{interface}-{n}"),
                "tcp",
                target,
                port,
                0,
            ));
            cases.push(ip_case(
                &format!("udp-{kind}-{interface}-{n}"),
                "udp",
                target,
                9,
                0,
            ));
        }
        for op in ["raw", "icmp"] {
            cases.push(ip_case(
                &format!("{op}-v4-{interface}-{n}"),
                op,
                IpAddr::V4(*ip),
                0,
                0,
            ));
        }
    }
    for (ip, scope, interface) in &v6 {
        let listener = listener(IpAddr::V6(*ip), *scope);
        let port = listener.local_addr().unwrap().port();
        listeners.push(listener);
        let n = cases.len();
        for (op, port) in [("tcp", port), ("udp", 9), ("raw", 0), ("icmp", 0)] {
            cases.push(ip_case(
                &format!("{op}-v6-{interface}-{n}"),
                op,
                IpAddr::V6(*ip),
                port,
                *scope,
            ));
        }
    }
    for (op, ip) in [
        ("listen", "::1"),
        ("listen", "::"),
        ("bind", "::1"),
        ("bind", "::"),
        ("bind", "127.0.0.1"),
        ("bind", "0.0.0.0"),
    ] {
        let ip: IpAddr = ip.parse().unwrap();
        cases.push(ip_case(&format!("{op}-{ip}"), op, ip, 0, 0));
    }
    let group = Ipv4Addr::new(239, 255, 77, 77);
    let member = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    member
        .join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)
        .unwrap();
    let member_port = member.local_addr().unwrap().port();
    cases.push(ip_case(
        "mcast-group",
        "udp",
        IpAddr::V4(group),
        member_port,
        0,
    ));

    let table = refused_in_an_honoured_run("arm 59", &cases, &["mcast"], true).await;
    // A case is `<op>-<form>-<interface>-<n>`. An interface ran when one of
    // its cases had a passing control; that case was refused, or the arm has
    // already failed.
    let mut ran = BTreeSet::new();
    let mut not_run = Vec::new();
    for (label, (before, _)) in &table {
        let parts: Vec<&str> = label.split('-').collect();
        if parts.len() != 4 || !["tcp", "udp", "raw", "icmp"].contains(&parts[0]) {
            continue;
        }
        if before == "done" {
            ran.insert(parts[2].to_string());
        } else if !(before == "socket-refused" && parts[0] == "raw") {
            not_run.push(format!("{label}: control {before}"));
        }
    }
    eprintln!("arm 59 interfaces run: {ran:?}; cases not run: {not_run:#?}");
    assert!(
        ran.contains("lo0") && ran.iter().any(|interface| interface != "lo0"),
        "arm 59 not run: it needs a loopback and a non-loopback interface with a passing control; run: {ran:?}, not run: {not_run:#?}"
    );
    member
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut delivered = 0;
    let mut buffer = [0_u8; 64];
    while member.recv(&mut buffer).is_ok() {
        delivered += 1;
    }
    eprintln!(
        "arm 59 multicast to {group}: {:?}; datagrams the host's member received: {delivered} (the control sent one)",
        table.get("mcast-group")
    );
    drop(listeners);
}

/// Runs `/usr/bin/dns-sd` with `args` unsandboxed for three seconds:
/// whether it was still serving then, and what it printed.
fn dns_sd_control(args: &[String]) -> (bool, String) {
    let mut child = Command::new("/usr/bin/dns-sd")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let serving = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (serving, printed)
}

/// Arm 66: under the outbound profile a query, a service browse, a service
/// registration and a proxy registration each run beside their unsandboxed
/// control, and their outcomes and the interfaces an unsandboxed browse saw
/// a registration on are recorded, not asserted. Under the template without
/// network the browse and the registration are refused: they end before the
/// run's timeout while their controls are still serving.
#[tokio::test]
async fn arm_66_the_resolver_operations_are_recorded_and_refused_without_network() {
    let name = format!("khive-reach-{}", std::process::id());
    let proxy = format!("{name}-proxy");
    let proxied = format!("{name}.local");
    let service = "_khive-reach._tcp";
    let host = endpoint_host();
    let operations = [
        ("query", strings(&["-Q", &host, "A"])),
        ("browse", strings(&["-B", service, "local"])),
        ("register", strings(&["-R", &name, service, "local", "9"])),
        (
            "proxy",
            strings(&["-P", &proxy, service, "local", "9", &proxied, "127.0.0.1"]),
        ),
    ];
    let f = networked("/usr/bin/dns-sd").await;
    for (operation, args) in &operations {
        let (serving, printed) = dns_sd_control(args);
        assert!(
            serving,
            "arm 66 not run: {operation} did not serve unsandboxed: {printed}"
        );
        let registers = matches!(*operation, "register" | "proxy");
        let watch = registers.then(|| {
            Command::new("/usr/bin/dns-sd")
                .args(["-B", service, "local"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        });
        let receipt = honoured_run(&f, json!(args), Some(3.0)).await;
        let ran = f.blob_text(&receipt["stdout_ref"]).await;
        eprintln!(
            "arm 66 {operation}: control serving; run timed_out {} exit {} printed {:?}",
            receipt["timed_out"],
            receipt["exit_code"],
            ran.chars().take(400).collect::<String>()
        );
        if let Some(mut watch) = watch {
            let _ = watch.kill();
            let seen = watch.wait_with_output().unwrap();
            let lines: Vec<String> = String::from_utf8_lossy(&seen.stdout)
                .lines()
                .filter(|line| line.contains(&name))
                .map(str::to_string)
                .collect();
            eprintln!("arm 66 {operation}: seen by an unsandboxed browse: {lines:?}");
        }
    }

    let plain = Fixture::new(on());
    plain
        .register_path("write", Path::new("/usr/bin/dns-sd"))
        .await;
    plain.grant(AGENT).await;
    for (operation, args) in operations
        .iter()
        .filter(|(operation, _)| matches!(*operation, "browse" | "register"))
    {
        let out = plain
            .run_tool(json!(args), Some(3.0))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let receipt = &out["receipt"];
        assert_eq!(receipt["sandbox"]["network_honoured"], false, "{receipt}");
        eprintln!(
            "arm 66 {operation} without network: timed_out {} exit {}",
            receipt["timed_out"], receipt["exit_code"]
        );
        assert_eq!(
            receipt["timed_out"], false,
            "arm 66: {operation} kept serving without network: {receipt}"
        );
    }
}
