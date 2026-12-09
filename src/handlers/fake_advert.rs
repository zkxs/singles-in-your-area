// This file is part of singles-in-your-area and is licenced under the GNU AGPL v3.0.
// See LICENSE file for full text.
// Copyright © 2026 Michael Ripley

use crate::advert_config::{Advert, Align, Case};
use crate::{CONFIG, GEOIP, PLAIN_TEXT_CONTENT_TYPE, iso_string};
use ab_glyph::FontVec;
use imageproc::drawing::{draw_text_mut, text_size};
use maxminddb::geoip2;
use std::io::Cursor;
use std::net::{IpAddr, SocketAddr};
use std::sync::LazyLock;
use tokio::sync::Semaphore;
use warp::http::{Response, StatusCode, header};

/// fallback fake location for when GeoIP lookup fails
const DEFAULT_CITY: &str = "your area";

static RENDER_SEMAPHORE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

static FONT: LazyLock<FontVec> = LazyLock::new(|| {
    FontVec::try_from_vec(Vec::from(include_bytes!("../resources/DejaVuSans-Bold.ttf") as &[u8]))
        .expect("Unable to load font")
});

/// handles a request to the /ad/<image_name> endpoint
pub async fn fake_advert_handler(image_name: String, socket_addr: Option<SocketAddr>) -> impl warp::Reply {
    match CONFIG.get(&image_name) {
        Some(advert) => {
            // attempt to generate the image
            let image = if let Some(socket_addr) = socket_addr {
                render_location_to_image(advert, get_city_from_ip(socket_addr.ip().to_canonical()))
                    .await
                    .map_err(|e| format!("Error encoding image: {e:?}"))
            } else {
                Err("no remote address".to_string())
            };

            match image {
                Ok(image) => {
                    // everything worked!
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, advert.output_format.mime_type())
                        .body(image)
                }
                Err(e) => {
                    // something went wrong with the image render
                    eprintln!("[{}] {}", iso_string(), e);
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
                        .body(e.into())
                }
            }
        }
        None => {
            // someone requested an image_name that isn't in our config file
            eprintln!("[{}] 404: {}", iso_string(), image_name);
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, PLAIN_TEXT_CONTENT_TYPE)
                .body("resource not found on server".into())
        }
    }
}

/// get an approximate city from an IP address, falling back to a default on failure
fn get_city_from_ip(addr: IpAddr) -> String {
    GEOIP
        .lookup(addr)
        .ok()
        .and_then(|lookup| lookup.decode::<geoip2::City>().ok())
        .flatten()
        .map(|city| city.city)
        .map(|city| city.names)
        .and_then(|names| names.english.map(|str| str.to_owned()))
        .unwrap_or_else(|| DEFAULT_CITY.to_owned())
}

/// Render some custom text over an image, where that custom text contains a location (e.g. "singles near New York City").
///
/// To reduce potential DoS effect, the number of concurrent running render jobs is limited to 2.
async fn render_location_to_image(advert: &'static Advert, location: String) -> Result<Vec<u8>, String> {
    let render_permit = RENDER_SEMAPHORE
        .acquire()
        .await
        .expect("render semaphore has been closed!");
    // Even though renders are fast, they're not fast in the context of CPU clock speeds. Best to put it on a blocking task thread.
    let result = tokio::task::spawn_blocking(move || render_location_to_image_sync(advert, location))
        .await
        .unwrap_or_else(|_| Err("image render task failed to complete".to_string()));
    drop(render_permit); // be very explicit about where the permit is dropped
    result
}

/// actual synchronous implementation of [`render_location_to_image`]
fn render_location_to_image_sync(advert: &Advert, location: String) -> Result<Vec<u8>, String> {
    // we need a fresh copy of the image to render to
    let mut image = advert.image.clone();

    // grab a bunch of fields out of the config just for ease of use later
    let image_width = advert.image_width;
    let image_height = advert.image_height;
    let text_x = advert.text_x;
    let text_y = advert.text_y;
    let text_scale = advert.text_scale;

    // handle the desired text case
    let location: String = match advert.text_case {
        Case::Default => location,
        Case::Upper => location.to_uppercase(),
    };

    // figure out how wide the text is
    let text: String = format!("{}{}", advert.text_prefix, location);
    let (text_width, _text_height): (u32, _) = text_size(text_scale, &*FONT, &text);
    // this panic is relatively safe is it is not directly controlled by untrusted users: it relies on your config and their geoip lookup
    let text_width: i32 = text_width.try_into().expect("text width too large to fit in an i32");

    // calculate x coordinate if we're centering the text
    let x = match advert.text_align {
        Align::Left => text_x,
        Align::Center => text_x.checked_sub(text_width / 2).unwrap_or(0),
    };

    // some special logging for the edge case where the text renders off the side of the image
    if x + text_width > image_width {
        let overflow = (x + text_width) - image_width;
        println!("[{}] hit, overflowed by {}px", iso_string(), overflow);
    } else {
        println!("[{}] hit", iso_string());
    }

    // render the text
    for frame in 0..advert.frames {
        let y = text_y + frame * image_height;
        draw_text_mut(&mut image, advert.text_color, x, y, text_scale, &*FONT, &text);
    }

    // encode the image
    let mut buffer: Vec<u8> = Vec::new();

    let image_result = if image.color().has_alpha() && !advert.output_format.has_alpha() {
        // handle the case where we need to throw away the alpha channel
        image
            .into_rgb8()
            .write_to(&mut Cursor::new(&mut buffer), advert.output_format.format())
    } else {
        image.write_to(&mut Cursor::new(&mut buffer), advert.output_format.format())
    };
    image_result.map_err(|e| format!("failed to encode output image: {e:?}"))?;
    Ok(buffer)
}
