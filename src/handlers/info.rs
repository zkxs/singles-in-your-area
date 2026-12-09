// This file is part of singles-in-your-area and is licenced under the GNU AGPL v3.0.
// See LICENSE file for full text.
// Copyright © 2026 Michael Ripley

use crate::{GEOIP, PLAIN_TEXT_CONTENT_TYPE};
use maxminddb::geoip2;
use std::io::Write;
use std::net::SocketAddr;
use warp::http::{HeaderMap, Response, StatusCode, header};

pub fn info_handler(socket_addr: Option<SocketAddr>, headers: HeaderMap) -> impl warp::Reply {
    let mut buf = Vec::new();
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
    if let Some(socket_addr) = socket_addr {
        // write IP
        let ip = socket_addr.ip();
        writeln!(buf, "ip: {ip}").expect("vec write failed");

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
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
        .body(buf)
}
