//! Map links: Ops makes plain Google Maps links everywhere (Directions,
//! Navigate, "Directions to all"). When the person picks Apple Maps in the
//! tray menu, the shell turns those links into Apple's unified map URLs
//! (macOS 15.4+, iOS 18.4+) and opens them in the Maps app. Ops needs no
//! desktop-only code.
//!
//! Google forms handled (all the ones Ops makes, checked 2026-12-05):
//! - `/maps/dir/?api=1&origin=&destination=&waypoints=a|b`
//! - `/maps/dir/A/B/C` (first is the start, last the destination)
//! - `/maps/search/?api=1&query=`
//! - `/maps?q=`
//!
//! Apple forms (developer.apple.com/documentation/mapkit/unified-map-urls):
//! - `/directions?source=&destination=&waypoint=…&waypoint=…&mode=driving`
//! - `/place?coordinate=lat,lng`
//! - `/search?query=`

use url::Url;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MapsApp {
    Apple,
    Google,
}

impl MapsApp {
    /// Mac defaults to Apple Maps. Windows Maps was retired by Microsoft in
    /// 2025, so Windows defaults to Google Maps in the browser.
    pub fn default_for_platform() -> Self {
        if cfg!(target_os = "macos") {
            MapsApp::Apple
        } else {
            MapsApp::Google
        }
    }

    pub fn from_setting(v: Option<&str>) -> Self {
        match v {
            Some("apple") => MapsApp::Apple,
            Some("google") => MapsApp::Google,
            _ => Self::default_for_platform(),
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            MapsApp::Apple => "apple",
            MapsApp::Google => "google",
        }
    }
}

/// A Google Maps link: google.com or google.ca (with or without www/maps.),
/// path under /maps.
pub fn is_google_maps(u: &Url) -> bool {
    let host = u.host_str().unwrap_or("");
    let host = host.strip_prefix("www.").or_else(|| host.strip_prefix("maps.")).unwrap_or(host);
    matches!(u.scheme(), "https" | "http")
        && matches!(host, "google.com" | "google.ca")
        && (u.path() == "/maps" || u.path().starts_with("/maps/") || u.host_str().is_some_and(|h| h.starts_with("maps.")))
}

pub fn is_apple_maps(u: &Url) -> bool {
    matches!(u.scheme(), "https" | "http") && u.host_str() == Some("maps.apple.com")
}

/// "53.5,-114.1" (spaces allowed): a coordinate pair, as Apple's `coordinate`.
fn as_coordinate(s: &str) -> Option<String> {
    let (a, b) = s.split_once(',')?;
    let lat: f64 = a.trim().parse().ok()?;
    let lng: f64 = b.trim().parse().ok()?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng)).then(|| format!("{},{}", a.trim(), b.trim()))
}

/// The Apple Maps link for a Google Maps link, or None when it can't be read
/// (then the original Google link opens, so nothing is lost).
pub fn google_to_apple(u: &Url) -> Option<Url> {
    if !is_google_maps(u) {
        return None;
    }
    let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned()).filter(|v| !v.trim().is_empty());
    let path = u.path().trim_end_matches('/');

    if path == "/maps/dir" || path.starts_with("/maps/dir/") {
        // Stops from the query (api=1 form) or from the path (/dir/A/B/C).
        let (source, waypoints, destination) = if path == "/maps/dir" {
            let wps = q("waypoints").map(|w| w.split('|').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default();
            (q("origin"), wps, q("destination")?)
        } else {
            let mut stops: Vec<String> = path["/maps/dir/".len()..]
                .split('/')
                .filter(|s| !s.is_empty() && !s.starts_with('@') && !s.starts_with("data="))
                .map(percent_decode)
                .collect();
            let destination = stops.pop()?;
            if stops.is_empty() {
                (None, vec![], destination)
            } else {
                let source = stops.remove(0);
                (Some(source), stops, destination)
            }
        };
        let mut out = Url::parse("https://maps.apple.com/directions").ok()?;
        {
            let mut p = out.query_pairs_mut();
            if let Some(s) = &source {
                p.append_pair("source", s);
            }
            for w in &waypoints {
                p.append_pair("waypoint", w);
            }
            p.append_pair("destination", &destination);
            let mode = match q("travelmode").as_deref() {
                Some("walking") => "walking",
                Some("transit") => "transit",
                Some("bicycling") => "cycling",
                _ => "driving",
            };
            p.append_pair("mode", mode);
        }
        return Some(out);
    }

    // A single place: /maps/search/?api=1&query=… , /maps?q=… , /maps/place/…
    let what = q("query").or_else(|| q("q")).or_else(|| {
        path.strip_prefix("/maps/place/").map(|rest| percent_decode(rest.split('/').next().unwrap_or("")))
    })?;
    let mut out;
    if let Some(c) = as_coordinate(&what) {
        out = Url::parse("https://maps.apple.com/place").ok()?;
        out.query_pairs_mut().append_pair("coordinate", &c);
    } else {
        out = Url::parse("https://maps.apple.com/search").ok()?;
        out.query_pairs_mut().append_pair("query", &what.replace('+', " "));
    }
    Some(out)
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apple(g: &str) -> String {
        google_to_apple(&Url::parse(g).unwrap()).map(|u| u.to_string()).unwrap_or_default()
    }

    #[test]
    fn single_destination_from_ops_directions() {
        assert_eq!(
            apple("https://www.google.com/maps/dir/?api=1&destination=55.17066,-118.79473"),
            "https://maps.apple.com/directions?destination=55.17066%2C-118.79473&mode=driving"
        );
    }

    #[test]
    fn route_keeps_every_stop_in_order() {
        let u = apple("https://www.google.com/maps/dir/?api=1&origin=55.1,-118.8&destination=55.1,-118.8&waypoints=55.2,-118.1|55.3,-117.9|55.4,-117.5");
        assert_eq!(
            u,
            "https://maps.apple.com/directions?source=55.1%2C-118.8&waypoint=55.2%2C-118.1&waypoint=55.3%2C-117.9&waypoint=55.4%2C-117.5&destination=55.1%2C-118.8&mode=driving"
        );
    }

    #[test]
    fn twelve_stops_none_dropped() {
        let wps: Vec<String> = (0..12).map(|i| format!("55.{i},-118.{i}")).collect();
        let g = format!("https://www.google.com/maps/dir/?api=1&destination=55,-118&waypoints={}", wps.join("|"));
        let a = google_to_apple(&Url::parse(&g).unwrap()).unwrap();
        let got: Vec<String> = a.query_pairs().filter(|(k, _)| k == "waypoint").map(|(_, v)| v.into_owned()).collect();
        assert_eq!(got, wps);
    }

    #[test]
    fn path_form_first_is_start_last_is_destination() {
        assert_eq!(
            apple("https://www.google.com/maps/dir/55.1,-118.8/55.2,-118.1/55.3,-117.9"),
            "https://maps.apple.com/directions?source=55.1%2C-118.8&waypoint=55.2%2C-118.1&destination=55.3%2C-117.9&mode=driving"
        );
    }

    #[test]
    fn search_and_q_coordinates_become_a_pin() {
        assert_eq!(apple("https://www.google.com/maps/search/?api=1&query=55.17066,-118.79473"), "https://maps.apple.com/place?coordinate=55.17066%2C-118.79473");
        assert_eq!(apple("https://www.google.com/maps?q=53.5,-113.5"), "https://maps.apple.com/place?coordinate=53.5%2C-113.5");
    }

    #[test]
    fn text_search_stays_a_search() {
        assert_eq!(apple("https://www.google.com/maps/search/?api=1&query=Northbound+yard"), "https://maps.apple.com/search?query=Northbound+yard");
    }

    #[test]
    fn unreadable_or_other_links_are_left_alone() {
        assert_eq!(apple("https://www.google.com/maps/dir/?api=1"), "");
        assert_eq!(apple("https://www.google.com/search?q=maps"), "");
        assert_eq!(apple("https://evil.com/maps/dir/?api=1&destination=1,1"), "");
        assert_eq!(apple("https://google.com.evil.com/maps?q=1,1"), "");
    }

    #[test]
    fn hosts() {
        assert!(is_google_maps(&Url::parse("https://maps.google.com/?q=1,1").unwrap()));
        assert!(is_google_maps(&Url::parse("https://www.google.ca/maps/dir/?api=1&destination=1,1").unwrap()));
        assert!(is_apple_maps(&Url::parse("https://maps.apple.com/place?coordinate=1,1").unwrap()));
    }
}
