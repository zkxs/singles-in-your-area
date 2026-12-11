// This file is part of singles-in-your-area and is licenced under the GNU AGPL v3.0.
// See LICENSE file for full text.
// Copyright © 2021-2026 Michael Ripley

use crate::handlers::{fake_advert_handler, info_handler};
use maxminddb::Reader as MaxMindReader;
use std::collections::HashMap;
use std::fs;
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::LazyLock;
use warp::Filter;
use warp::http::{Response, StatusCode, header};

#[cfg(not(target_env = "msvc"))]
use tikv_jemallocator::Jemalloc;

use crate::advert_config::*;

mod advert_config;
mod handlers;

const PORT: u16 = 3035;

#[cfg(not(target_env = "msvc"))]
#[global_allocator]
static GLOBAL: Jemalloc = Jemalloc;

type GeoIp = MaxMindReader<Vec<u8>>;
type Config = HashMap<String, Advert>;

static CONFIG: LazyLock<Config> = LazyLock::new(load_config);
static PLAIN_TEXT_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
static GEOIP: LazyLock<GeoIp> = LazyLock::new(load_geoip_db);

/// load the config file and referenced images
fn load_config() -> Config {
    let config = fs::read_to_string("config.toml").expect("failed to open config.toml");
    let config: HashMap<String, AdvertDefinition> = toml::from_str(&config).expect("failed to deserialize config.toml");
    let config: Config = config.into_iter().map(|(path, ad)| (path, Advert::open(ad))).collect();
    config
}

/// open the GeoIP DB from disk
fn load_geoip_db() -> GeoIp {
    maxminddb::Reader::open_readfile("GeoLite2-City.mmdb").expect("failed to load geoip database")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!(
        "[{}] Initializing {} {}",
        iso_string(),
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );

    println!("[{}] Done loading images", iso_string());

    // simple version endpoint at web root
    let root = warp::path::end()
        .and(warp::get())
        .map(|| format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")));

    let ip = warp::path("ip")
        .and(warp::get())
        .and(warp::filters::addr::remote())
        .map(|addr: Option<SocketAddr>| {
            if let Some(addr) = addr {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
                    .body(format!("{}", addr.ip()))
            } else {
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
                    .body("no ip address".to_string())
            }
        });

    let info = warp::path("info")
        .and(warp::get())
        .and(warp::filters::addr::remote())
        .and(warp::filters::header::headers_cloned())
        .and(warp::filters::query::query())
        .then(info_handler);

    // the advert endpoint, hosted at /ads/<image_name>
    let adverts = warp::path!("ads" / String)
        .and(warp::get())
        .and(warp::filters::addr::remote())
        .then(fake_advert_handler);

    let routes = root.or(ip).or(info).or(adverts);

    println!("[{}] Starting web server on port {}...", iso_string(), PORT);
    warp::serve(routes).run((Ipv6Addr::UNSPECIFIED, PORT)).await;
}

/// current time as an ISO-8601 string
fn iso_string() -> String {
    format!("{:.3}", jiff::Timestamp::now())
}
