//! HTTP GET with retries and optional basic auth.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, NaiveDateTime, Utc};
use ureq::config::RedirectAuthHeaders;

const USER_AGENT: &str = "mambu-openapi-fetcher/1.0";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Retries after the first attempt.
const MAX_RETRIES: u32 = 3;
const RETRY_STATUSES: [u16; 5] = [429, 500, 502, 503, 504];
/// Statuses whose `Retry-After` header is honoured.
const RETRY_AFTER_STATUSES: [u16; 3] = [413, 429, 503];

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

/// The one HTTP operation the fetcher needs.
pub trait HttpClient: Sync {
    fn get(&self, url: &str) -> Result<Response, String>;
}

/// The outcome of a single attempt.
#[derive(Debug)]
pub struct Attempt {
    pub result: Result<Response, String>,
    pub retry_after: Option<u64>,
}

/// Run `attempt` until it gives a final answer or retries run out.
pub fn with_retries(
    mut attempt: impl FnMut() -> Attempt,
    mut sleep: impl FnMut(Duration),
) -> Result<Response, String> {
    let mut retries = 0;
    loop {
        let Attempt {
            result,
            retry_after,
        } = attempt();
        let retry_after = retry_after
            .filter(|_| matches!(&result, Ok(r) if RETRY_AFTER_STATUSES.contains(&r.status)));
        let retryable = match &result {
            Ok(r) => RETRY_STATUSES.contains(&r.status) || retry_after.is_some(),
            Err(_) => true,
        };
        if !retryable {
            return result;
        }
        if retries == MAX_RETRIES {
            return result.and_then(|r| Err(format!("too many {} error responses", r.status)));
        }
        retries += 1;
        // Immediate first retry, then 2s and 4s.
        let backoff = if retries == 1 { 0 } else { 1 << (retries - 1) };
        sleep(Duration::from_secs(retry_after.unwrap_or(backoff)));
    }
}

/// `Retry-After` as seconds from `now`: delta-seconds or any RFC 7231 HTTP-date.
/// Past dates give 0, unparseable values `None`.
fn parse_retry_after(value: &str, now: DateTime<Utc>) -> Option<u64> {
    const DATE_FORMATS: [&str; 3] = [
        "%a, %d %b %Y %H:%M:%S GMT", // IMF-fixdate
        "%A, %d-%b-%y %H:%M:%S GMT", // RFC 850
        "%a %b %e %H:%M:%S %Y",      // asctime
    ];
    let value = value.trim();
    if let Ok(seconds) = value.parse() {
        return Some(seconds);
    }
    let date = DATE_FORMATS
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())?;
    let delay = date.and_utc().timestamp() - now.timestamp();
    Some(u64::try_from(delay).unwrap_or(0))
}

/// Basic auth header value. Latin-1 where possible, UTF-8 otherwise.
fn basic_auth(user: &str, password: &str) -> String {
    let pair = format!("{user}:{password}");
    let bytes = pair
        .chars()
        .map(u8::try_from)
        .collect::<Result<Vec<u8>, _>>()
        .unwrap_or_else(|_| pair.clone().into_bytes());
    format!("Basic {}", STANDARD.encode(bytes))
}

pub struct UreqClient {
    agent: ureq::Agent,
    authorization: Option<String>,
}

impl UreqClient {
    pub fn new(auth: Option<&(String, String)>) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .timeout_connect(Some(TIMEOUT))
            .timeout_recv_response(Some(TIMEOUT))
            .timeout_per_read(Some(TIMEOUT))
            .timeout_per_write(Some(TIMEOUT))
            .max_idle_connections(64)
            .max_idle_connections_per_host(64)
            .max_redirects(30)
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .build()
            .into();
        Self {
            agent,
            authorization: auth.map(|(user, password)| basic_auth(user, password)),
        }
    }

    fn attempt(&self, url: &str) -> Attempt {
        let mut request = self.agent.get(url);
        if let Some(value) = &self.authorization {
            request = request.header("Authorization", value);
        }
        let mut retry_after = None;
        let result = request
            .call()
            .and_then(|mut response| {
                retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| parse_retry_after(v, Utc::now()));
                let status = response.status().as_u16();
                let body = response
                    .body_mut()
                    .with_config()
                    .limit(u64::MAX)
                    .lossy_utf8(true)
                    .read_to_string()?;
                Ok(Response { status, body })
            })
            .map_err(|e| e.to_string());
        Attempt {
            result,
            retry_after,
        }
    }
}

impl HttpClient for UreqClient {
    fn get(&self, url: &str) -> Result<Response, String> {
        with_retries(|| self.attempt(url), std::thread::sleep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(statuses: &[u16], retry_after: Option<u64>) -> (Result<u16, String>, Vec<u64>) {
        let mut statuses = statuses.iter().copied();
        let mut slept = Vec::new();
        let result = with_retries(
            || Attempt {
                result: Ok(Response {
                    status: statuses.next().expect("too many attempts"),
                    body: String::new(),
                }),
                retry_after,
            },
            |d| slept.push(d.as_secs()),
        );
        (result.map(|r| r.status), slept)
    }

    #[test]
    fn retries_server_errors_with_backoff() {
        assert_eq!(run(&[500, 502, 200], None), (Ok(200), vec![0, 2]));
    }

    #[test]
    fn gives_up_after_three_retries() {
        let (result, slept) = run(&[503, 503, 503, 503], None);
        assert!(result.is_err());
        assert_eq!(slept, vec![0, 2, 4]);
    }

    #[test]
    fn honours_retry_after_and_passes_other_statuses_through() {
        assert_eq!(run(&[429, 200], Some(7)), (Ok(200), vec![7]));
        assert_eq!(run(&[404], Some(7)), (Ok(404), vec![]));
    }

    #[test]
    fn retries_413_only_with_retry_after() {
        assert_eq!(run(&[413, 200], Some(7)), (Ok(200), vec![7]));
        assert_eq!(run(&[413], None), (Ok(413), vec![]));
    }

    /// Sun, 06 Nov 1994 08:49:00 GMT, 37s before the RFC 7231 example date.
    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(784_111_740, 0).unwrap()
    }

    #[test]
    fn parses_retry_after_seconds() {
        assert_eq!(parse_retry_after("120", now()), Some(120));
        assert_eq!(parse_retry_after(" 0 ", now()), Some(0));
    }

    #[test]
    fn parses_retry_after_http_dates() {
        for value in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(parse_retry_after(value, now()), Some(37), "{value}");
        }
    }

    #[test]
    fn past_retry_after_date_means_no_delay() {
        let value = "Sun, 06 Nov 1994 08:48:00 GMT";
        assert_eq!(parse_retry_after(value, now()), Some(0));
    }

    #[test]
    fn ignores_invalid_retry_after() {
        for value in ["", "-1", "1.5", "soon", "Sun, 32 Nov 1994 08:49:37 GMT"] {
            assert_eq!(parse_retry_after(value, now()), None, "{value}");
        }
    }

    #[test]
    fn encodes_basic_auth() {
        assert_eq!(basic_auth("user", "pass"), "Basic dXNlcjpwYXNz");
    }
}
