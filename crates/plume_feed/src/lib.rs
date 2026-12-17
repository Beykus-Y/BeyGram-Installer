//! Offline signed-update contract. This crate never downloads, executes, or installs a package.

use std::{io, io::Read, str::FromStr};

use ring::{digest, signature};
use serde::Deserialize;
use url::{Origin, Url};

pub const MAX_METADATA_BYTES: usize = 16 * 1024;
pub const MAX_PACKAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_LIFETIME_SECONDS: u64 = 30 * 24 * 60 * 60;
const SIGNATURE_CONTEXT: &[u8] = b"BeyGram Installer feed\0";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Release,
    Dev,
}

/// Three or four numeric components; omitted fourth component is zero.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version([u32; 4]);

impl FromStr for Version {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        let mut components = [0; 4];
        let mut count = 0;
        for chunk in value.split('.') {
            if count == components.len()
                || chunk.is_empty()
                || !chunk.bytes().all(|byte| byte.is_ascii_digit())
                || (chunk.len() > 1 && chunk.starts_with('0'))
            {
                return Err(Error::Metadata);
            }
            components[count] = chunk.parse().map_err(|_| Error::Metadata)?;
            count += 1;
        }
        if count < 3 {
            return Err(Error::Metadata);
        }
        Ok(Self(components))
    }
}

/// The highest applied update (including the installed version), for this channel only.
#[derive(Clone, Copy, Debug)]
pub struct UpdateFloor {
    pub version: Version,
    pub build: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Feed metadata exceeds the maximum size")]
    MetadataTooLarge,
    #[error("Feed signature did not verify against the channel key")]
    Signature,
    #[error("Invalid feed metadata")]
    Metadata,
    #[error("Feed schema is unsupported")]
    UnsupportedSchema,
    #[error("Feed channel differs from the selected channel")]
    WrongChannel,
    #[error("Package URL does not match the trusted HTTPS origin")]
    Origin,
    #[error("Feed metadata is expired or has not yet become valid")]
    Stale,
    #[error("This package requires a newer iOS version")]
    UnsupportedOs,
    #[error("Update would downgrade the installed or previously applied build")]
    Downgrade,
    #[error("This build is already applied")]
    NotNewer,
    #[error("Package size does not match signed metadata")]
    PackageSize,
    #[error("Package SHA-256 does not match signed metadata")]
    PackageDigest,
    #[error("Could not read package bytes")]
    Io(#[from] io::Error),
}

/// Out-of-band trust configuration. Construct separately for Release and DEV.
pub struct Verifier {
    channel: Channel,
    public_key: [u8; 32],
    origin: Origin,
}

impl Verifier {
    /// Accepts an HTTPS origin such as https://packages.example.invalid, not a path.
    pub fn new(channel: Channel, public_key: [u8; 32], origin: &str) -> Result<Self, Error> {
        let url = https_url(origin)?;
        if url.path() != "/" || url.query().is_some() {
            return Err(Error::Origin);
        }
        Ok(Self {
            channel,
            public_key,
            origin: url.origin(),
        })
    }

    /// Verify the detached Ed25519 signature over the context prefix and exact JSON bytes.
    /// The caller provides a UTC clock, device OS version, and this channel's applied floor.
    pub fn verify(
        &self,
        json: &[u8],
        detached_signature: &[u8],
        now_unix: u64,
        device_ios: [u32; 3],
        floor: Option<UpdateFloor>,
    ) -> Result<VerifiedManifest, Error> {
        if json.len() > MAX_METADATA_BYTES {
            return Err(Error::MetadataTooLarge);
        }
        let message = [SIGNATURE_CONTEXT, json].concat();
        signature::UnparsedPublicKey::new(&signature::ED25519, self.public_key)
            .verify(&message, detached_signature)
            .map_err(|_| Error::Signature)?;

        let header: Header = serde_json::from_slice(json).map_err(|_| Error::Metadata)?;
        if header.schema != 1 {
            return Err(Error::UnsupportedSchema);
        }
        let metadata: Metadata = serde_json::from_slice(json).map_err(|_| Error::Metadata)?;
        if metadata.channel != self.channel {
            return Err(Error::WrongChannel);
        }
        let version = metadata.version.parse()?;
        if metadata.build == 0 || !(1..=MAX_PACKAGE_BYTES).contains(&metadata.size) {
            return Err(Error::Metadata);
        }
        let lifetime = metadata
            .expires_at
            .checked_sub(metadata.published_at)
            .filter(|seconds| (1..=MAX_LIFETIME_SECONDS).contains(seconds));
        if lifetime.is_none() {
            return Err(Error::Metadata);
        }
        if now_unix < metadata.published_at || now_unix >= metadata.expires_at {
            return Err(Error::Stale);
        }
        if device_ios < metadata.minimum_ios {
            return Err(Error::UnsupportedOs);
        }
        if let Some(floor) = floor {
            if metadata.build < floor.build || version < floor.version {
                return Err(Error::Downgrade);
            }
            if metadata.build == floor.build {
                return Err(Error::NotNewer);
            }
        }
        let url = https_url(&metadata.url)?;
        if url.origin() != self.origin {
            return Err(Error::Origin);
        }
        let mut sha256 = [0; 32];
        hex::decode_to_slice(&metadata.sha256, &mut sha256).map_err(|_| Error::Metadata)?;
        Ok(VerifiedManifest {
            channel: metadata.channel,
            version,
            build: metadata.build,
            url,
            size: metadata.size,
            sha256,
        })
    }
}

fn https_url(value: &str) -> Result<Url, Error> {
    let tail = value.strip_prefix("https://").ok_or(Error::Origin)?;
    let authority = tail.split(['/', '?', '#']).next().ok_or(Error::Origin)?;
    if authority.is_empty()
        || authority.contains('@')
        || value.contains('\\')
        || value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(Error::Origin);
    }
    let url = Url::parse(value).map_err(|_| Error::Origin)?;
    if url.host().is_none() || url.fragment().is_some() {
        return Err(Error::Origin);
    }
    Ok(url)
}

#[derive(Deserialize)]
struct Header {
    schema: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    #[serde(rename = "schema")]
    _schema: u32,
    channel: Channel,
    version: String,
    build: u64,
    url: String,
    size: u64,
    sha256: String,
    minimum_ios: [u32; 3],
    published_at: u64,
    expires_at: u64,
}

#[derive(Debug)]
pub struct VerifiedManifest {
    channel: Channel,
    version: Version,
    build: u64,
    url: Url,
    size: u64,
    sha256: [u8; 32],
}

impl VerifiedManifest {
    pub fn channel(&self) -> Channel {
        self.channel
    }

    pub fn version(&self) -> Version {
        self.version
    }

    pub fn build(&self) -> u64 {
        self.build
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Verifies only these bytes. Future callers must keep verified staging bytes immutable.
    pub fn verify_package(&self, reader: impl Read) -> Result<(), Error> {
        let mut reader = reader.take(self.size + 1);
        let mut digest = digest::Context::new(&digest::SHA256);
        let mut buffer = [0; 16 * 1024];
        let mut total = 0;
        loop {
            let count = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            };
            total += count as u64;
            if total > self.size {
                return Err(Error::PackageSize);
            }
            digest.update(&buffer[..count]);
        }
        if total != self.size {
            return Err(Error::PackageSize);
        }
        if digest.finish().as_ref() != self.sha256.as_slice() {
            return Err(Error::PackageDigest);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
