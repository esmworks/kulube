//! Pulling an image from a registry without Docker: the OCI distribution API over HTTPS. Every blob is named by the
//! sha256 of its bytes, so each one is checked as it arrives and kept under that name; a blob already kept is not
//! fetched again, which also spares the registry's limit on anonymous pulls.

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MANIFEST_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";

/// Where an image comes from, as written after `FROM`.
#[derive(Debug, PartialEq)]
pub struct Reference {
    pub registry: String,
    pub repository: String,
    /// A tag or a `sha256:` digest.
    pub version: String,
}

impl Reference {
    pub fn parse(text: &str) -> Result<Reference> {
        let (name, version) = match text.split_once('@') {
            Some((name, digest)) => (name, digest.to_string()),
            None => match text.rsplit_once(':') {
                Some((name, tag)) if !tag.contains('/') => (name, tag.to_string()),
                _ => (text, "latest".to_string()),
            },
        };
        let (registry, repository) = match name.split_once('/') {
            // Docker Hub's name for people is not where its registry answers.
            Some(("docker.io" | "index.docker.io" | "registry-1.docker.io", rest)) => {
                let rest = if rest.contains('/') { rest.to_string() } else { format!("library/{rest}") };
                ("registry-1.docker.io".to_string(), rest)
            }
            Some((host, rest)) if host.contains('.') || host.contains(':') || host == "localhost" => {
                (host.to_string(), rest.to_string())
            }
            _ if name.contains('/') => ("registry-1.docker.io".to_string(), name.to_string()),
            _ => ("registry-1.docker.io".to_string(), format!("library/{name}")),
        };
        if repository.is_empty() || version.is_empty() {
            bail!("{text} is not an image reference");
        }
        Ok(Reference { registry, repository, version })
    }
}

/// What a pulled image is made of.
pub struct Pulled {
    /// The digest of the image's manifest for this machine's platform.
    pub digest: String,
    pub config: Config,
    /// The layers' blobs (compressed tar archives), lowest first.
    pub layers: Vec<PathBuf>,
}

#[derive(Debug, Default, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Config {
    #[serde(default)]
    pub env: Option<Vec<String>>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub labels: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub exposed_ports: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    media_type: Option<String>,
    #[serde(default)]
    manifests: Vec<Entry>,
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
}

#[derive(Deserialize)]
struct Entry {
    digest: String,
    platform: Option<Platform>,
}

#[derive(Deserialize)]
struct Platform {
    architecture: String,
    os: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    digest: String,
    media_type: Option<String>,
}

#[derive(Deserialize)]
struct ImageJson {
    #[serde(default)]
    config: Config,
}

/// Pulls the variant of `reference` for Linux on this processor into `blobs`.
pub fn pull(reference: &Reference, blobs: &Path) -> Result<Pulled> {
    let client = Client::new(reference);
    let (bytes, digest) = client.manifest(&reference.version)?;
    let mut manifest: Manifest = serde_json::from_slice(&bytes).context("the manifest is not readable")?;
    let mut digest = digest;
    if !manifest.manifests.is_empty() {
        let chosen = manifest
            .manifests
            .iter()
            .find(|m| m.platform.as_ref().is_some_and(|p| p.os == "linux" && p.architecture == crate::arch::IMAGE))
            .ok_or_else(|| anyhow!("the image has no linux/{} variant", crate::arch::IMAGE))?;
        let (bytes, platform_digest) = client.manifest(&chosen.digest)?;
        manifest = serde_json::from_slice(&bytes).context("the platform manifest is not readable")?;
        digest = platform_digest;
    }
    if manifest.media_type.as_deref().is_some_and(|t| t.contains("index") || t.contains("list")) {
        bail!("the registry gave a nested index, which is not supported");
    }
    let config = manifest.config.context("the manifest names no config")?;
    let config_path = client.blob(&config.digest, blobs)?;
    let image: ImageJson =
        serde_json::from_slice(&std::fs::read(config_path)?).context("the config is not readable")?;
    let mut layers = Vec::new();
    for layer in &manifest.layers {
        if layer.media_type.as_deref().is_some_and(|t| !t.contains("tar")) {
            bail!("layer {} is not a tar archive ({:?})", layer.digest, layer.media_type);
        }
        layers.push(client.blob(&layer.digest, blobs)?);
    }
    Ok(Pulled { digest, config: image.config, layers })
}

struct Client<'a> {
    reference: &'a Reference,
    agent: ureq::Agent,
    token: std::cell::RefCell<Option<String>>,
}

impl<'a> Client<'a> {
    fn new(reference: &'a Reference) -> Self {
        Client { reference, agent: ureq::Agent::new_with_defaults(), token: Default::default() }
    }

    fn url(&self, kind: &str, name: &str) -> String {
        format!("https://{}/v2/{}/{kind}/{name}", self.reference.registry, self.reference.repository)
    }

    /// The manifest's bytes and digest; when asked by digest, the bytes must hash to it.
    fn manifest(&self, version: &str) -> Result<(Vec<u8>, String)> {
        let mut response = self.get(&self.url("manifests", version), Some(MANIFEST_TYPES))?;
        let mut bytes = Vec::new();
        response.body_mut().with_config().limit(16 << 20).reader().read_to_end(&mut bytes)?;
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        if version.starts_with("sha256:") && digest != version {
            bail!("the manifest {version} arrived as {digest}");
        }
        Ok((bytes, digest))
    }

    /// The path of the blob in `blobs`, fetched and checked unless it is there already.
    fn blob(&self, digest: &str, blobs: &Path) -> Result<PathBuf> {
        let hash = digest.strip_prefix("sha256:").ok_or_else(|| anyhow!("{digest} is not a sha256 digest"))?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("{digest} is not a sha256 digest");
        }
        let path = blobs.join(hash);
        if path.is_file() {
            return Ok(path);
        }
        std::fs::create_dir_all(blobs)?;
        let partial = blobs.join(format!("{hash}.partial-{}", crate::paths::writer_tag()));
        let mut response = self.get(&self.url("blobs", digest), None)?;
        let mut reader = response.body_mut().with_config().limit(u64::MAX).reader();
        let mut out = File::create(&partial)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let data = buf.get(..n).context("a blob read returned more than its buffer")?;
            hasher.update(data);
            if let Err(e) = out.write_all(data) {
                let _ = std::fs::remove_file(&partial);
                return Err(e.into());
            }
        }
        out.sync_all()?;
        let got = hex(&hasher.finalize());
        if got != hash {
            let _ = std::fs::remove_file(&partial);
            bail!("blob {digest} arrived as sha256:{got}");
        }
        std::fs::rename(&partial, &path)?;
        Ok(path)
    }

    fn get(&self, url: &str, accept: Option<&str>) -> Result<ureq::http::Response<ureq::Body>> {
        for attempt in 0..2 {
            let mut request = self.agent.get(url).config().http_status_as_error(false).build();
            if let Some(accept) = accept {
                request = request.header("Accept", accept);
            }
            if let Some(token) = self.token.borrow().as_ref() {
                request = request.header("Authorization", &format!("Bearer {token}"));
            }
            let response = request.call().with_context(|| format!("{url} cannot be reached"))?;
            match response.status().as_u16() {
                200 => return Ok(response),
                401 if attempt == 0 => {
                    let challenge = response
                        .headers()
                        .get("www-authenticate")
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| anyhow!("{url} asks for a sign-in it does not describe"))?
                        .to_string();
                    *self.token.borrow_mut() = Some(self.token_for(&challenge)?);
                }
                status => bail!("{url} answered {status}"),
            }
        }
        bail!("{url} refused the registry's own token")
    }

    /// An anonymous pull token, from the service the registry's challenge names.
    fn token_for(&self, challenge: &str) -> Result<String> {
        let fields = challenge_fields(challenge);
        let realm = fields.get("realm").ok_or_else(|| anyhow!("the registry's challenge names no realm"))?;
        let mut request = self.agent.get(realm.as_str());
        if let Some(service) = fields.get("service") {
            request = request.query("service", service);
        }
        let scope =
            fields.get("scope").cloned().unwrap_or_else(|| format!("repository:{}:pull", self.reference.repository));
        request = request.query("scope", &scope);
        #[derive(Deserialize)]
        struct Token {
            token: Option<String>,
            access_token: Option<String>,
        }
        let token: Token = request.call().context("no pull token")?.body_mut().read_json()?;
        token.token.or(token.access_token).ok_or_else(|| anyhow!("the token service gave no token"))
    }
}

/// The `key="value"` pairs of a `Bearer` challenge.
fn challenge_fields(challenge: &str) -> BTreeMap<String, String> {
    let rest = challenge.trim().strip_prefix("Bearer").unwrap_or(challenge).trim();
    let mut fields = BTreeMap::new();
    let mut chars = rest.chars().peekable();
    loop {
        let key: String =
            chars.by_ref().skip_while(|c| *c == ',' || c.is_whitespace()).take_while(|c| *c != '=').collect();
        if key.is_empty() {
            break;
        }
        let value: String = if chars.peek() == Some(&'"') {
            chars.next();
            chars.by_ref().take_while(|c| *c != '"').collect()
        } else {
            chars.by_ref().take_while(|c| *c != ',').collect()
        };
        fields.insert(key.trim().to_string(), value);
    }
    fields
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_name_is_an_official_docker_hub_image() {
        let r = Reference::parse("debian:bookworm-slim").unwrap();
        assert_eq!(
            (r.registry.as_str(), r.repository.as_str(), r.version.as_str()),
            ("registry-1.docker.io", "library/debian", "bookworm-slim")
        );
        let r = Reference::parse("ghcr.io/owner/app@sha256:ab").unwrap();
        assert_eq!(
            (r.registry.as_str(), r.repository.as_str(), r.version.as_str()),
            ("ghcr.io", "owner/app", "sha256:ab")
        );
        assert_eq!(Reference::parse("localhost:5000/x").unwrap().version, "latest");
        let hub = Reference::parse("docker.io/alpine:3.20").unwrap();
        assert_eq!((hub.registry.as_str(), hub.repository.as_str()), ("registry-1.docker.io", "library/alpine"));
        assert_eq!(Reference::parse("docker.io/moby/buildkit:x").unwrap().repository, "moby/buildkit");
    }

    #[test]
    fn a_challenge_gives_its_realm_service_and_scope() {
        let f = challenge_fields(
            r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/debian:pull""#,
        );
        assert_eq!(f["realm"], "https://auth.docker.io/token");
        assert_eq!(f["service"], "registry.docker.io");
        assert_eq!(f["scope"], "repository:library/debian:pull");
    }
}
