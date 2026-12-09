// This file is part of singles-in-your-area and is licenced under the GNU AGPL v3.0.
// See LICENSE file for full text.
// Copyright © 2026 Michael Ripley

use crate::{GEOIP, PLAIN_TEXT_CONTENT_TYPE};
use hickory_resolver::Resolver as HickoryResolver;
use hickory_resolver::net::runtime::TokioRuntimeProvider as HickoryTokioRuntimeProvider;
use maxminddb::geoip2;
use serde::Deserialize;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::LazyLock;
use std::time::Duration;
use surge_ping::{Client as PingClient, IcmpPacket, PingIdentifier, PingSequence, SurgeError};
use warp::http::{HeaderMap, Response, StatusCode, header};

#[derive(Deserialize, Debug)]
pub struct InfoQuery {
    ip: Option<IpAddr>,
    ping: Option<bool>,
}

pub async fn info_handler(socket_addr: Option<SocketAddr>, headers: HeaderMap, query: InfoQuery) -> impl warp::Reply {
    let mut buf = Vec::new();

    // write headers only if we're doing self info. This doesn't really make sense for arbitrary IP info.
    if query.ip.is_none() {
        let mut last_header_name = None;
        for (name, value) in headers.into_iter() {
            let name = if let Some(name) = name {
                last_header_name = Some(name);
                // we set this in the previous line: the unwrap cannot fail
                #[allow(clippy::unwrap_used)]
                last_header_name.as_ref().unwrap()
            } else {
                last_header_name.as_ref().expect("first header name was unset")
            };
            write!(buf, "{name}: ").expect("vec write failed");
            buf.extend_from_slice(value.as_bytes());
            buf.push(b'\n');
        }
    }

    if let Some(socket_addr) = socket_addr {
        // write IP: either self, or whichever one was provided
        let ip = if let Some(query_ip) = query.ip {
            query_ip.to_canonical()
        } else {
            socket_addr.ip().to_canonical()
        };
        match ip {
            IpAddr::V4(ipv4) => {
                writeln!(buf, "ip: {ipv4}").expect("vec write failed");
            }
            IpAddr::V6(ipv6) => {
                if let Some(ipv4) = ipv6.to_ipv4_mapped() {
                    // handle case where an ipv6 socket receives an ipv4 connection
                    writeln!(buf, "ip: {ipv4}").expect("vec write failed");
                } else {
                    writeln!(buf, "ip: {ipv6}").expect("vec write failed");
                }
            }
        }

        // write hostname
        let hostname = reverse_dns_lookup(ip).await;
        if let Some(hostname) = hostname {
            writeln!(buf, "hostname: {hostname}").expect("vec write failed");
        }

        // write ISP info
        let lookup = GEOIP.lookup(ip).ok();
        if let Some(lookup) = lookup {
            let isp = lookup.decode::<geoip2::Isp>().ok().flatten();
            if let Some(isp) = isp {
                if let Some(isp_name) = isp.isp {
                    writeln!(buf, "isp: {isp_name}").expect("vec write failed");
                }
                if let Some(organization) = isp.organization {
                    writeln!(buf, "isp: {organization}").expect("vec write failed");
                }
            }

            // write city info
            let city = lookup.decode::<geoip2::City>().ok().flatten();
            if let Some(city) = city {
                // coordinates
                if let Some(latitude) = city.location.latitude
                    && let Some(longitude) = city.location.longitude
                {
                    if let Some(accuracy_radius) = city.location.accuracy_radius {
                        writeln!(buf, "coordinates: {latitude}, {longitude} ±{accuracy_radius}km")
                            .expect("vec write failed");
                    } else {
                        writeln!(buf, "coordinates: {latitude}, {longitude}").expect("vec write failed");
                    }
                }

                // timezone
                if let Some(time_zone) = city.location.time_zone {
                    writeln!(buf, "timezone: {time_zone}").expect("vec write failed");
                }

                // city name
                if let Some(city) = city.city.names.english {
                    writeln!(buf, "city: {city}").expect("vec write failed");
                }

                // city "address"
                if !city.subdivisions.is_empty() {
                    let mut subdivisions = String::new();
                    let mut first_subdivision = true;
                    for subdivision in city.subdivisions {
                        let subdivision_name = subdivision.names.english.unwrap_or("");
                        if first_subdivision {
                            // record that we've done the first subdivision
                            first_subdivision = false;
                        } else {
                            // this isn't the first, so we need a delimiter before we write this part
                            subdivisions.push_str(", ");
                        }
                        subdivisions.push_str(subdivision_name);
                    }
                    writeln!(buf, "city location: {subdivisions}").expect("vec write failed");
                }
            }

            // write country
            let country = lookup
                .decode::<geoip2::Country>()
                .ok()
                .flatten()
                .map(|country| country.country)
                .map(|country| country.names)
                .and_then(|names| names.english);
            if let Some(country) = country {
                writeln!(buf, "country: {country}").expect("vec write failed");
            }
        }

        // handle ping
        if matches!(query.ping, Some(true)) {
            match ping(ip).await {
                Ok((packet, duration)) => {
                    // Speed of light in vacuum is 299792458 m/s
                    // Converted to km/ms is 299.792458 m/s
                    // Light is slower in fiber: about 68% as fast. 203.85887144
                    // We're measuring round trip time, so divide by 2. 101.92943572
                    // Final result is the expected fastest possible km/ms of a packet:
                    const DISTANCE_FACTOR: f64 = 101.92943572;

                    #[allow(clippy::cast_precision_loss)]
                    let time_ms = duration.as_micros() as f64 / 1000.0;
                    let max_distance = time_ms * DISTANCE_FACTOR;
                    match packet {
                        IcmpPacket::V4(packet) => {
                            let size = packet.get_size();
                            let ttl = packet.get_ttl();
                            if let Some(ttl) = ttl {
                                writeln!(
                                    buf,
                                    "ping: size={size} ttl={ttl} time={time_ms:.3}ms dist<{max_distance:.3}km"
                                )
                                .expect("vec write failed");
                            } else {
                                writeln!(
                                    buf,
                                    "ping: size={size} ttl=None time={time_ms:.3}ms dist<{max_distance:.3}km"
                                )
                                .expect("vec write failed");
                            }
                        }
                        IcmpPacket::V6(packet) => {
                            let size = packet.get_size();
                            let ttl = packet.get_max_hop_limit();
                            writeln!(
                                buf,
                                "ping: size={size} ttl={ttl}, time={time_ms:.3}ms dist<{max_distance:.3}km"
                            )
                            .expect("vec write failed");
                        }
                    }
                }
                Err(e) => writeln!(buf, "ping error: {e:?}").expect("vec write failed"),
            };
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
        .body(buf)
}

static PING_CLIENT_IPV4: LazyLock<PingClient> = LazyLock::new(|| {
    PingClient::new(&surge_ping::Config::builder().kind(surge_ping::ICMP::V4).build())
        .expect("Failed to initialize IPv4 pinger")
});
static PING_CLIENT_IPV6: LazyLock<PingClient> = LazyLock::new(|| {
    PingClient::new(&surge_ping::Config::builder().kind(surge_ping::ICMP::V6).build())
        .expect("Failed to initialize IPv6 pinger")
});

async fn ping(ip: IpAddr) -> Result<(IcmpPacket, Duration), SurgeError> {
    let client = match ip {
        IpAddr::V4(_) => &*PING_CLIENT_IPV4,
        IpAddr::V6(_) => &*PING_CLIENT_IPV6,
    };
    let mut pinger = client.pinger(ip, PingIdentifier(rand::random())).await;
    pinger.timeout(Duration::from_secs(5));
    // Payload bytes to be sent. 56, which translates to 64 ICMP data bytes when combined with the 8 bytes of ICMP header data.
    static PAYLOAD: [u8; 56] = [0; 56];
    pinger.ping(PingSequence(0), &PAYLOAD).await
}

static DNS_RESOLVER: LazyLock<HickoryResolver<HickoryTokioRuntimeProvider>> = LazyLock::new(|| {
    HickoryResolver::builder_with_config(
        hickory_resolver::config::ResolverConfig::udp_and_tcp(&hickory_resolver::config::GOOGLE),
        HickoryTokioRuntimeProvider::default(),
    )
    .build()
    .expect("Failed to initialize DNS resolver")
});

async fn reverse_dns_lookup(ip: IpAddr) -> Option<String> {
    let arpa_addr = match ip {
        IpAddr::V4(ipv4) => ipv4_to_arpa(ipv4),
        IpAddr::V6(ipv6) => ipv6_to_arpa(ipv6),
    };
    match DNS_RESOLVER.reverse_lookup(arpa_addr).await {
        Ok(lookup) => {
            use hickory_resolver::proto::rr::RData;
            lookup
                .answers()
                .iter()
                .filter_map(|record| {
                    if let RData::PTR(ptr) = &record.data {
                        Some(ptr.to_utf8())
                    } else {
                        None
                    }
                })
                .next()
        }
        Err(e) => {
            eprintln!("dns lookup error: {}", e);
            None
        }
    }
}

/// Format an IPv4 address for reverse DNS lookup
fn ipv4_to_arpa(ip: Ipv4Addr) -> String {
    let octets = ip.octets();
    format!("{}.{}.{}.{}.in-addr.arpa.", octets[3], octets[2], octets[1], octets[0])
}

/// Format an IPv6 address for reverse DNS lookup
fn ipv6_to_arpa(ip: Ipv6Addr) -> String {
    let segments = ip.segments();
    format!(
        "{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.{}.ip6.arpa.",
        nibble_0(segments[7]),
        nibble_1(segments[7]),
        nibble_2(segments[7]),
        nibble_3(segments[7]),
        nibble_0(segments[6]),
        nibble_1(segments[6]),
        nibble_2(segments[6]),
        nibble_3(segments[6]),
        nibble_0(segments[5]),
        nibble_1(segments[5]),
        nibble_2(segments[5]),
        nibble_3(segments[5]),
        nibble_0(segments[4]),
        nibble_1(segments[4]),
        nibble_2(segments[4]),
        nibble_3(segments[4]),
        nibble_0(segments[3]),
        nibble_1(segments[3]),
        nibble_2(segments[3]),
        nibble_3(segments[3]),
        nibble_0(segments[2]),
        nibble_1(segments[2]),
        nibble_2(segments[2]),
        nibble_3(segments[2]),
        nibble_0(segments[1]),
        nibble_1(segments[1]),
        nibble_2(segments[1]),
        nibble_3(segments[1]),
        nibble_0(segments[0]),
        nibble_1(segments[0]),
        nibble_2(segments[0]),
        nibble_3(segments[0]),
    )
}

/// least significant nibble of "0x3210" is 0
#[inline(always)]
fn nibble_0(segment: u16) -> char {
    nibble_as_hex((segment & 0x000f) as u8)
}

/// least significant nibble of "0x3210" is 1
#[inline(always)]
fn nibble_1(segment: u16) -> char {
    nibble_as_hex(((segment & 0x00f0) >> 4) as u8)
}

/// least significant nibble of "0x3210" is 2
#[inline(always)]
fn nibble_2(segment: u16) -> char {
    nibble_as_hex(((segment & 0x0f00) >> 8) as u8)
}

/// least significant nibble of "0x3210" is 3
#[inline(always)]
fn nibble_3(segment: u16) -> char {
    nibble_as_hex(((segment & 0xf000) >> 12) as u8)
}

#[inline(always)]
fn nibble_as_hex(nibble: u8) -> char {
    static NIBBLE_LOOKUP: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    NIBBLE_LOOKUP[nibble as usize]
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_ipv4_arpa() {
        assert_eq!(ipv4_to_arpa(Ipv4Addr::new(127, 0, 0, 1)), "1.0.0.127.in-addr.arpa.");
    }

    #[test]
    fn test_ipv6_arpa() {
        assert_eq!(
            ipv6_to_arpa(Ipv6Addr::new(
                0x2001, 0x0db8, 0x0000, 0x0000, 0x0000, 0x0000, 0x0567, 0x89ab
            )),
            "b.a.9.8.7.6.5.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa."
        );
    }
}
