//! A minimal libpcap binding, loaded at runtime: the handful of calls
//! PortFinder needs (list interfaces, open one, set a filter, read a
//! frame). The library comes from the system — libpcap on macOS / Linux,
//! Npcap's `wpcap.dll` on Windows — so nothing links against it at build
//! time, a missing Npcap is an ordinary error instead of a crash, and no
//! binding crate pins an old `windows-sys`.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

use libloading::{Library, Symbol};

const ERRBUF_SIZE: usize = 256;
const IF_LOOPBACK: u32 = 1;
const NETMASK_UNKNOWN: u32 = 0xffff_ffff;

#[repr(C)]
struct PcapIf {
    next: *mut PcapIf,
    name: *const c_char,
    description: *const c_char,
    addresses: *mut PcapAddr,
    flags: u32,
}

#[repr(C)]
struct PcapAddr {
    next: *mut PcapAddr,
    addr: *const u8,
    netmask: *const u8,
    broadaddr: *const u8,
    dstaddr: *const u8,
}

#[repr(C)]
struct BpfProgram {
    len: c_uint,
    insns: *mut c_void,
}

/// `struct timeval` as libpcap stores it: two 32-bit `long`s on Windows,
/// 16 bytes on 64-bit Unix.
#[cfg(windows)]
type TimeVal = [i32; 2];
#[cfg(not(windows))]
type TimeVal = [i64; 2];

#[repr(C)]
struct PktHdr {
    ts: TimeVal,
    caplen: u32,
    len: u32,
}

type Pcap = c_void;

/// The library, opened once. Every call below borrows its symbols.
fn lib() -> Result<&'static Library, String> {
    static LIB: OnceLock<Result<Library, String>> = OnceLock::new();
    LIB.get_or_init(open_library).as_ref().map_err(Clone::clone)
}

#[cfg(target_os = "macos")]
fn open_library() -> Result<Library, String> {
    unsafe { Library::new("/usr/lib/libpcap.A.dylib") }.map_err(|e| format!("libpcap: {e}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_library() -> Result<Library, String> {
    let mut last = String::new();
    for name in ["libpcap.so.1", "libpcap.so.0.8", "libpcap.so"] {
        match unsafe { Library::new(name) } {
            Ok(lib) => return Ok(lib),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("libpcap not found ({last}); install libpcap"))
}

#[cfg(windows)]
fn open_library() -> Result<Library, String> {
    use libloading::os::windows::{Library as WinLibrary, LOAD_WITH_ALTERED_SEARCH_PATH};
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    // Npcap keeps wpcap.dll (and the Packet.dll it loads) in its own
    // folder; the altered search path finds Packet.dll beside it.
    let path = std::path::Path::new(&root).join(r"System32\Npcap\wpcap.dll");
    unsafe { WinLibrary::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH) }
        .map(Library::from)
        .map_err(|e| format!("Npcap (wpcap.dll): {e}"))
}

/// Look up one function. The name must end in `\0`.
fn sym<T>(name: &[u8]) -> Result<Symbol<'static, T>, String> {
    let lib = lib()?;
    unsafe { lib.get(name) }.map_err(|e| {
        let shown = String::from_utf8_lossy(&name[..name.len() - 1]);
        format!("libpcap is missing {shown}: {e}")
    })
}

fn errbuf_string(buf: &[c_char; ERRBUF_SIZE]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn opt_string(p: *const c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// A capture-capable interface.
#[derive(Clone, Debug)]
pub struct Device {
    pub name: String,
    pub desc: Option<String>,
    pub loopback: bool,
    pub addresses: Vec<IpAddr>,
}

/// Every interface libpcap can capture on (`pcap_findalldevs`).
pub fn devices() -> Result<Vec<Device>, String> {
    let findalldevs =
        sym::<unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int>(b"pcap_findalldevs\0")?;
    let freealldevs = sym::<unsafe extern "C" fn(*mut PcapIf)>(b"pcap_freealldevs\0")?;
    let mut errbuf = [0 as c_char; ERRBUF_SIZE];
    let mut head: *mut PcapIf = std::ptr::null_mut();
    if unsafe { findalldevs(&mut head, errbuf.as_mut_ptr()) } != 0 {
        return Err(errbuf_string(&errbuf));
    }
    let mut out = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        let dev = unsafe { &*cur };
        let mut addresses = Vec::new();
        let mut a = dev.addresses;
        while !a.is_null() {
            let addr = unsafe { &*a };
            if let Some(ip) = unsafe { sockaddr_ip(addr.addr) } {
                addresses.push(ip);
            }
            a = addr.next;
        }
        if let Some(name) = opt_string(dev.name) {
            out.push(Device {
                name,
                desc: opt_string(dev.description),
                loopback: dev.flags & IF_LOOPBACK != 0,
                addresses,
            });
        }
        cur = dev.next;
    }
    unsafe { freealldevs(head) };
    Ok(out)
}

/// The IP in a `struct sockaddr`, if it's IPv4 / IPv6. BSD-derived
/// systems lead with a length byte and a one-byte family; Linux and
/// Windows with a two-byte family. The address offsets match on all.
unsafe fn sockaddr_ip(sa: *const u8) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let family = unsafe { *sa.add(1) } as u16;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    let family = unsafe { (sa as *const u16).read_unaligned() };
    const AF_INET: u16 = 2;
    #[cfg(target_os = "macos")]
    const AF_INET6: u16 = 30;
    #[cfg(windows)]
    const AF_INET6: u16 = 23;
    #[cfg(all(unix, not(target_os = "macos")))]
    const AF_INET6: u16 = 10;
    match family {
        AF_INET => {
            let b = unsafe { std::slice::from_raw_parts(sa.add(4), 4) };
            Some(IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3])))
        }
        AF_INET6 => {
            let mut b = [0u8; 16];
            b.copy_from_slice(unsafe { std::slice::from_raw_parts(sa.add(8), 16) });
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

/// An open, activated capture handle (`pcap_t`), closed on drop.
pub struct Capture {
    handle: *mut Pcap,
}

impl Capture {
    /// `pcap_create` + options + `pcap_activate`. The error text is
    /// libpcap's own (e.g. "BIOCPROMISC: Operation not supported").
    pub fn open(iface: &str, promisc: bool, snaplen: i32, timeout_ms: i32) -> Result<Self, String> {
        let create =
            sym::<unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut Pcap>(b"pcap_create\0")?;
        let set_snaplen =
            sym::<unsafe extern "C" fn(*mut Pcap, c_int) -> c_int>(b"pcap_set_snaplen\0")?;
        let set_promisc =
            sym::<unsafe extern "C" fn(*mut Pcap, c_int) -> c_int>(b"pcap_set_promisc\0")?;
        let set_timeout =
            sym::<unsafe extern "C" fn(*mut Pcap, c_int) -> c_int>(b"pcap_set_timeout\0")?;
        let activate = sym::<unsafe extern "C" fn(*mut Pcap) -> c_int>(b"pcap_activate\0")?;
        let name = CString::new(iface).map_err(|e| e.to_string())?;
        let mut errbuf = [0 as c_char; ERRBUF_SIZE];
        let handle = unsafe { create(name.as_ptr(), errbuf.as_mut_ptr()) };
        if handle.is_null() {
            return Err(errbuf_string(&errbuf));
        }
        let cap = Capture { handle };
        unsafe {
            set_snaplen(handle, snaplen);
            set_promisc(handle, promisc as c_int);
            set_timeout(handle, timeout_ms);
        }
        // Negative is an error; positive is a warning and the handle works.
        let status = unsafe { activate(handle) };
        if status < 0 {
            return Err(cap.error_text(status));
        }
        Ok(cap)
    }

    /// libpcap's message for a failed call: `pcap_geterr`, falling back
    /// to `pcap_statustostr` when the handle carries no text.
    fn error_text(&self, status: c_int) -> String {
        let geterr = sym::<unsafe extern "C" fn(*mut Pcap) -> *const c_char>(b"pcap_geterr\0");
        let text = geterr
            .ok()
            .and_then(|f| opt_string(unsafe { f(self.handle) }))
            .filter(|s| !s.is_empty());
        text.unwrap_or_else(|| {
            sym::<unsafe extern "C" fn(c_int) -> *const c_char>(b"pcap_statustostr\0")
                .ok()
                .and_then(|f| opt_string(unsafe { f(status) }))
                .unwrap_or_else(|| format!("libpcap error {status}"))
        })
    }

    /// Compile and install a BPF filter (`pcap_compile` + `pcap_setfilter`).
    pub fn filter(&mut self, expr: &str) -> Result<(), String> {
        let compile = sym::<
            unsafe extern "C" fn(*mut Pcap, *mut BpfProgram, *const c_char, c_int, u32) -> c_int,
        >(b"pcap_compile\0")?;
        let setfilter =
            sym::<unsafe extern "C" fn(*mut Pcap, *mut BpfProgram) -> c_int>(b"pcap_setfilter\0")?;
        let freecode = sym::<unsafe extern "C" fn(*mut BpfProgram)>(b"pcap_freecode\0")?;
        let expr = CString::new(expr).map_err(|e| e.to_string())?;
        let mut prog = BpfProgram {
            len: 0,
            insns: std::ptr::null_mut(),
        };
        let status = unsafe { compile(self.handle, &mut prog, expr.as_ptr(), 1, NETMASK_UNKNOWN) };
        if status != 0 {
            return Err(self.error_text(status));
        }
        let status = unsafe { setfilter(self.handle, &mut prog) };
        unsafe { freecode(&mut prog) };
        if status != 0 {
            return Err(self.error_text(status));
        }
        Ok(())
    }

    /// The next frame (`pcap_next_ex`), or `None` when the read timeout
    /// expired first.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        let next_ex = sym::<
            unsafe extern "C" fn(*mut Pcap, *mut *mut PktHdr, *mut *const u8) -> c_int,
        >(b"pcap_next_ex\0")?;
        let mut hdr: *mut PktHdr = std::ptr::null_mut();
        let mut data: *const u8 = std::ptr::null();
        match unsafe { next_ex(self.handle, &mut hdr, &mut data) } {
            1 => {
                let len = unsafe { (*hdr).caplen } as usize;
                Ok(Some(
                    unsafe { std::slice::from_raw_parts(data, len) }.to_vec(),
                ))
            }
            0 => Ok(None),
            status => Err(self.error_text(status)),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Ok(close) = sym::<unsafe extern "C" fn(*mut Pcap)>(b"pcap_close\0") {
            unsafe { close(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loading the system libpcap and listing interfaces works wherever
    /// the library exists (macOS always; CI's Linux runners too).
    #[cfg(not(windows))]
    #[test]
    fn lists_devices_from_the_system_library() {
        let devs = devices().expect("libpcap loads and lists devices");
        assert!(
            devs.iter().any(|d| d.loopback),
            "a loopback device: {devs:?}"
        );
    }

    #[test]
    fn reads_ipv4_from_a_sockaddr() {
        let mut sa = [0u8; 16];
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        {
            sa[0] = 16;
            sa[1] = 2;
        }
        #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
        sa[..2].copy_from_slice(&2u16.to_ne_bytes());
        sa[4..8].copy_from_slice(&[192, 168, 1, 20]);
        assert_eq!(
            unsafe { sockaddr_ip(sa.as_ptr()) },
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)))
        );
    }
}
