//! The hub's HTTP side: the approval, the offer, the state.

use std::io::Write;
use std::net::{IpAddr, UdpSocket};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context};
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method, RequestBuilder, Response, Url};
use serde_json::{json, Value};

/// The hub's cookie with a browser's key (intercom#115).
const KEY: &str = "interkom_device";
/// How long a phone waits for the hub to hear that it left.
const LEAVE: Duration = Duration::from_secs(3);
/// The page asks this often while it waits for the cutter's yes.
const ASK_EVERY: Duration = Duration::from_secs(2);

/// The hub, as all phones of this machine see it: they share one key, so the cutter is asked once.
#[derive(Clone)]
pub struct Hub {
    base: Url,
    http: Client,
    key: Option<String>,
    /// This machine's address on the way to the hub.
    pub my_address: IpAddr,
}

impl Hub {
    /// `key_file` keeps the key from run to run.
    pub async fn new(base: Url, key_file: &Path) -> anyhow::Result<Self> {
        let key = match std::fs::read_to_string(key_file) {
            Ok(key) => Some(key.trim().to_string()).filter(|k| {
                let whole =
                    k.len() == 64 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !whole {
                    tracing::warn!("{} holds no key: a new one", key_file.display());
                }
                whole
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context(format!("cannot read {}", key_file.display())),
        };
        let http = Client::builder().timeout(Duration::from_secs(10)).build()?;
        let my_address = my_address(&base).await?;
        Ok(Self {
            base,
            http,
            key,
            my_address,
        })
    }

    fn request(&self, method: Method, path: &str) -> anyhow::Result<RequestBuilder> {
        let request = self.http.request(method, self.base.join(path)?);
        Ok(match &self.key {
            Some(key) => request.header(COOKIE, format!("{KEY}={key}")),
            None => request,
        })
    }

    /// Wait until the hub lets this machine join, at most `within`.
    pub async fn join(
        &mut self,
        name: &str,
        key_file: &Path,
        within: Duration,
    ) -> anyhow::Result<()> {
        let end = Instant::now() + within;
        let mut told = false;
        loop {
            let answer = self
                .request(Method::POST, "/api/phone/access")?
                .json(&json!({ "display": name }))
                .send()
                .await
                .context("the hub does not answer")?;
            ensure!(
                answer.status().is_success(),
                "the hub refuses the question for the approval: {}",
                answer.status()
            );
            if self.key.is_none() {
                self.key = key_of(&answer);
                if let Some(key) = &self.key {
                    keep(key_file, key)
                        .with_context(|| format!("cannot write {}", key_file.display()))?;
                }
            }
            let answer: Value = answer.json().await?;
            match answer["state"].as_str() {
                Some("approved") => return Ok(()),
                Some("denied") => bail!("the cutter refused \"{name}\"; ask again in 10 minutes"),
                Some("new" | "waiting") => {}
                _ => bail!("the hub's answer about the approval is not known: {answer}"),
            }
            if answer["state"] == "waiting" && !std::mem::replace(&mut told, true) {
                tracing::warn!("the cutter has to approve \"{name}\" on the strih computer");
            }
            ensure!(
                Instant::now() + ASK_EVERY < end,
                "the cutter did not approve \"{name}\" within {} s",
                within.as_secs()
            );
            tokio::time::sleep(ASK_EVERY).await;
        }
    }

    /// The call's id and the hub's SDP.
    pub async fn offer(
        &self,
        sdp: &str,
        name: &str,
        replaces: Option<&str>,
    ) -> anyhow::Result<(String, String)> {
        let mut body = json!({ "sdp": sdp, "display": name });
        if let Some(id) = replaces {
            body["replaces"] = json!(id);
        }
        let request = self.request(Method::POST, "/api/phone/offer")?.json(&body);
        let answer = request.send().await.context("the hub does not answer")?;
        let status = answer.status();
        let answer = answer.text().await?;
        ensure!(
            status.is_success(),
            "the hub refuses the call: {status} {answer}"
        );
        let answer: Value = serde_json::from_str(&answer)?;
        match (answer["id"].as_str(), answer["sdp"].as_str()) {
            (Some(id), Some(sdp)) => Ok((id.to_string(), sdp.to_string())),
            _ => bail!("the hub's answer has no call"),
        }
    }

    /// Free the place at once. When the hub does not hear it, its own check does it.
    pub async fn leave(&self, id: &str) {
        let done = match self.request(Method::DELETE, &format!("/api/phone/{id}")) {
            Ok(request) => request
                .timeout(LEAVE)
                .send()
                .await
                .map_err(anyhow::Error::from),
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            tracing::warn!("the hub did not hear that a phone left: {e:#}");
        }
    }

    /// Read the state as the page does, beside the call: only the work for the hub counts.
    pub fn read_state(&self) {
        let Ok(request) = self.request(Method::GET, "/api/state") else {
            return;
        };
        tokio::spawn(async move {
            let read = async { request.send().await?.bytes().await };
            if let Err(e) = read.await {
                tracing::debug!("the hub's state: {e}");
            }
        });
    }
}

/// Looked up once: a slow name server must not stop the running calls.
async fn my_address(hub: &Url) -> anyhow::Result<IpAddr> {
    let host = hub.host_str().context("the hub's address has no host")?;
    let port = hub.port_or_known_default().unwrap_or(80);
    let mut found = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("no address for {host}"))?;
    // the rig's network is IPv4
    let hub = found
        .find(|a| a.is_ipv4())
        .context("the hub has no IPv4 address")?;
    // sends nothing: the kernel only chooses the way
    let way = UdpSocket::bind("0.0.0.0:0")?;
    way.connect(hub)?;
    Ok(way.local_addr()?.ip())
}

fn key_of(answer: &Response) -> Option<String> {
    let cookies = answer.headers().get_all(SET_COOKIE);
    cookies.iter().find_map(|c| {
        let (name, rest) = c.to_str().ok()?.split_once('=')?;
        (name == KEY).then(|| rest.split(';').next().unwrap_or(rest).to_string())
    })
}

/// For its owner only: the key opens the intercom. Whole or not at all.
fn keep(file: &Path, key: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = file.with_extension("new");
    let mut options = std::fs::OpenOptions::new();
    let mut out = options
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    writeln!(out, "{key}")?;
    out.sync_all()?;
    std::fs::rename(new, file)
}
