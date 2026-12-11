//! Detection of bot-challenge pages returned instead of search results.
//!
//! A challenge is not an error and not "no results": the source was reachable
//! but refused to serve results to this browser. The classifier matches
//! structural markers of the recorded challenge pages (DuckDuckGo anomaly
//! modal, Cloudflare interstitial, Google "unusual traffic", Mojeek/altcha)
//! rather than loose words such as "captcha", so an article *about* CAPTCHAs
//! is not mistaken for one.

/// The detected challenge family and the marker that identified it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Challenge {
    pub kind: &'static str,
    pub marker: &'static str,
}

/// Markers are grouped per vendor; the first matching group wins.
const FAMILIES: &[(&str, &[&str])] = &[
    (
        "duckduckgo_anomaly",
        &[
            "data-testid=\"anomaly-modal\"",
            "anomaly-modal__title",
            "anomaly-modal__puzzle",
            "bots use DuckDuckGo too",
        ],
    ),
    (
        "cloudflare_challenge",
        &[
            "cf-browser-verification",
            "/cdn-cgi/challenge-platform",
            "cf_chl_opt",
            "_cf_chl_opt",
            "Checking your browser before accessing",
            "Enable JavaScript and cookies to continue",
        ],
    ),
    (
        "google_unusual_traffic",
        &[
            "Our systems have detected unusual traffic",
            "unusual traffic from your computer network",
            "id=\"captcha-form\"",
            "/sorry/index?",
        ],
    ),
    // Mojeek answers two different refusals: a challenge shell that needs
    // JavaScript (`captcha-wrap`, altcha) and, once the browser has executed
    // it, a plain 403 page that names the automated queries.
    (
        "mojeek_automated_queries",
        &[
            "appears to be sending automated queries",
            "process your search at this time",
            "we can&#39;t process your search",
        ],
    ),
    (
        "mojeek_captcha",
        &[
            "captcha-wrap",
            "JavaScript is required to complete this challenge",
        ],
    ),
    (
        "altcha_challenge",
        &["altcha-widget", "altcha.js", "altcha-script"],
    ),
    (
        "recaptcha_challenge",
        &[
            "g-recaptcha",
            "grecaptcha.execute",
            "h-captcha\"",
            "hcaptcha.com/1/api.js",
        ],
    ),
];

/// Detects a challenge page, returning the family and the matched marker.
#[must_use]
pub fn detect(body: &str) -> Option<Challenge> {
    for (kind, markers) in FAMILIES {
        for marker in *markers {
            if body.contains(marker) {
                return Some(Challenge { kind, marker });
            }
        }
    }
    None
}

/// True when `body` is a challenge page.
#[must_use]
pub fn is_challenge(body: &str) -> bool {
    detect(body).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_words_are_not_a_challenge() {
        let article = "<html><body><h1>CAPTCHA</h1>\
            <p>A CAPTCHA is a challenge-response test used to determine whether \
            the user is human. Sites such as Cloudflare and Google use one.</p>\
            <p>Please complete the following challenge later.</p></body></html>";
        assert_eq!(detect(article), None);
    }

    #[test]
    fn markers_are_case_sensitive_structural_strings() {
        assert_eq!(
            detect("<div data-testid=\"anomaly-modal\"></div>")
                .expect("ddg anomaly")
                .kind,
            "duckduckgo_anomaly"
        );
        assert_eq!(
            detect("<script src=\"/cdn-cgi/challenge-platform/h/b/orchestrate/jsch/v1\"></script>")
                .expect("cloudflare")
                .kind,
            "cloudflare_challenge"
        );
        assert_eq!(
            detect("<p>Our systems have detected unusual traffic from your computer network</p>")
                .expect("google")
                .kind,
            "google_unusual_traffic"
        );
        assert_eq!(
            detect("<div class=\"captcha-wrap\"><p>JavaScript is required to complete this challenge.</p></div>")
                .expect("mojeek")
                .kind,
            "mojeek_captcha"
        );
        assert_eq!(
            detect("<h2>Sorry your network appears to be sending automated queries so we can\n process your search at this time.</h2>")
                .expect("mojeek 403")
                .kind,
            "mojeek_automated_queries"
        );
    }
}
