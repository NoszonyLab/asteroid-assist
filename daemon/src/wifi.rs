//! The address of the watch on the Wi-Fi.

use std::{
    ffi::CStr,
    net::{IpAddr, Ipv4Addr},
    path::Path,
    ptr,
};

/// The first private IPv4 address of a Wi-Fi interface: Home Assistant takes
/// only a local address for a client.
pub fn address() -> Option<IpAddr> {
    interfaces().into_iter().find_map(|(name, address)| {
        let wifi = Path::new("/sys/class/net")
            .join(&name)
            .join("phy80211")
            .exists();
        (wifi && address.is_private()).then_some(IpAddr::V4(address))
    })
}

fn interfaces() -> Vec<(String, Ipv4Addr)> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: the list is read before it is freed, and its pointers are those
    // of getifaddrs: names end with NUL and an AF_INET address is a sockaddr_in.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut next = list;
        while let Some(entry) = next.as_ref() {
            let address = entry.ifa_addr;
            if !address.is_null()
                && i32::from((*address).sa_family) == libc::AF_INET
                && entry.ifa_flags & libc::IFF_UP as libc::c_uint != 0
            {
                let address = ptr::read_unaligned(address.cast::<libc::sockaddr_in>());
                found.push((
                    CStr::from_ptr(entry.ifa_name)
                        .to_string_lossy()
                        .into_owned(),
                    Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)),
                ));
            }
            next = entry.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_loopback_is_found() {
        assert!(
            super::interfaces()
                .iter()
                .any(|(_, address)| address.is_loopback())
        );
    }
}
