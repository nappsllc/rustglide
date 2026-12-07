//! IPv4 addresses of this machine's network interfaces (with netmasks):
//! shown in the window so a hub's address can be typed on other machines,
//! and used for per-interface discovery broadcasts (a direct cable has no
//! default route, so a plain 255.255.255.255 broadcast may miss it).

use std::net::Ipv4Addr;

fn keep(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified()
}

#[cfg(unix)]
pub fn ipv4s() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    use core::ffi::{c_char, c_int, c_uint, c_void};
    #[repr(C)]
    struct IfAddrs {
        next: *mut IfAddrs,
        name: *mut c_char,
        flags: c_uint,
        addr: *mut SockAddr,
        netmask: *mut SockAddr,
        dst: *mut SockAddr,
        data: *mut c_void,
    }
    // sockaddr_in: BSD has a length byte before the family.
    #[repr(C)]
    struct SockAddr {
        #[cfg(target_os = "macos")]
        len: u8,
        #[cfg(target_os = "macos")]
        family: u8,
        #[cfg(not(target_os = "macos"))]
        family: u16,
        port: u16,
        addr: [u8; 4],
    }
    unsafe extern "C" {
        fn getifaddrs(out: *mut *mut IfAddrs) -> c_int;
        fn freeifaddrs(p: *mut IfAddrs);
    }
    const AF_INET: u16 = 2;
    const IFF_UP: c_uint = 1;
    let mut out = Vec::new();
    unsafe {
        let mut head: *mut IfAddrs = core::ptr::null_mut();
        if getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let i = &*p;
            if i.flags & IFF_UP != 0 && !i.addr.is_null() && !i.netmask.is_null() && u16::from((*i.addr).family) == AF_INET {
                let ip = Ipv4Addr::from((*i.addr).addr);
                let mask = Ipv4Addr::from((*i.netmask).addr);
                if keep(ip) && !out.iter().any(|(a, _)| *a == ip) {
                    out.push((ip, mask));
                }
            }
            p = i.next;
        }
        freeifaddrs(head);
    }
    out
}

#[cfg(windows)]
pub fn ipv4s() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH};
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let mut out = Vec::new();
    let mut size: u32 = 32 * 1024;
    for _ in 0..3 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let p = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let rc = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER, None, Some(p), &mut size) };
        if rc == 111 {
            continue; // ERROR_BUFFER_OVERFLOW: size updated
        }
        if rc != 0 {
            return out;
        }
        unsafe {
            let mut a = p;
            while !a.is_null() {
                let ad = &*a;
                if ad.OperStatus == IfOperStatusUp {
                    let mut u = ad.FirstUnicastAddress;
                    while !u.is_null() {
                        let ua = &*u;
                        let sa = ua.Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                            let bits = ua.OnLinkPrefixLength.min(32) as u32;
                            let mask = Ipv4Addr::from(if bits == 0 { 0 } else { u32::MAX << (32 - bits) });
                            if keep(ip) && !out.iter().any(|(x, _)| *x == ip) {
                                out.push((ip, mask));
                            }
                        }
                        u = ua.Next;
                    }
                }
                a = ad.Next;
            }
        }
        break;
    }
    out
}
