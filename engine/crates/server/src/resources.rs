//! `resources/read` of a stored artifact, in bounded chunks.
//!
//! Ported from `src/hoi4_agent_tools/core/artifact-resource.ts` (`readArtifactResource`). The
//! bytes come from the `artifacts.read` and `artifacts.describe` operations of `hoi4-artifacts`,
//! which check that the artifact belongs to the workspace. The skills of a mod are
//! answered by the TypeScript part, the server status by [`crate::server_record`].

use hoi4_core::canonical::canonical_json;
use hoi4_core::ops::{OpContext, Registry};
use serde_json::{Value, json};
use url::Url;

use crate::shaping::ToolError;
use crate::workspace::Resolver;

/// One read returns at most this many bytes.
pub const ARTIFACT_READ_BYTES: u64 = 1_048_576;
/// A read of an image without selectors returns the whole file up to this size.
pub const ARTIFACT_IMAGE_WHOLE_READ_BYTES: u64 = 16_777_216;
const CHUNK_METADATA_KEY: &str = "io.github.hoopsmc/hoi4-agent-tools.artifact-byte-range";
const MAX_URI_LENGTH: usize = 8_192;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn refused(code: &str, message: &str) -> ToolError {
    ToolError::new(code, message)
}

/// Whether a picture of this type is sent whole when it fits.
pub fn is_whole_read_image(mime_type: &str) -> bool {
    mime_type.starts_with("image/") && mime_type != "image/svg+xml"
}

pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16) | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8) | u32::from(chunk.get(2).copied().unwrap_or(0));
        for position in 0..4 {
            if position <= chunk.len() {
                out.push(char::from(ALPHABET[((word >> (18 - 6 * position)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The address of an artifact, checked and split.
struct Address {
    uri: Url,
    workspace_id: String,
    offset: u64,
    length: u64,
    /// The client chose a range itself.
    ranged: bool,
    manifest: bool,
}

fn range_parameter(value: Option<&str>, fallback: u64, minimum: u64, maximum: u64) -> Result<u64, ToolError> {
    let Some(text) = value else { return Ok(fallback) };
    let invalid = || refused("ARTIFACT_RANGE_INVALID", "Artifact byte range is invalid");
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    text.parse::<u64>().ok().filter(|value| (minimum..=maximum).contains(value)).ok_or_else(invalid)
}

fn address(text: &str) -> Result<Address, ToolError> {
    let invalid = || refused("RESOURCE_URI_INVALID", "Resource URI is invalid");
    if text.encode_utf16().count() > MAX_URI_LENGTH {
        return Err(invalid());
    }
    let uri = Url::parse(text).map_err(|_| invalid())?;
    let segments: Vec<&str> = uri.path().split('/').collect();
    let shaped = uri.scheme() == "hoi4-agent"
        && uri.host_str() == Some("workspace")
        && segments.len() == 6
        && segments[0].is_empty()
        && segments[2] == "artifact"
        && segments[1..].iter().all(|segment| !segment.is_empty());
    // A workspace id holds no character that needs an escape.
    if !shaped || segments[1].contains('%') {
        return Err(invalid());
    }
    let workspace_id = segments[1].to_owned();
    if uri.fragment().is_some_and(|fragment| !fragment.is_empty()) || !uri.username().is_empty() || uri.password().is_some() || uri.port().is_some() {
        return Err(refused("RESOURCE_URI_INVALID", "Resource URI is not canonical"));
    }
    let (mut offset, mut length, mut metadata) = (None, None, None);
    for (name, value) in uri.query_pairs() {
        let slot = match name.as_ref() {
            "offset" => &mut offset,
            "length" => &mut length,
            "metadata" => &mut metadata,
            _ => return Err(refused("RESOURCE_SELECTOR_INVALID", "Resource selector is not supported")),
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(refused("RESOURCE_SELECTOR_INVALID", "Resource selectors may not be repeated"));
        }
    }
    if metadata.as_deref().is_some_and(|metadata| metadata != "manifest") {
        return Err(refused("ARTIFACT_METADATA_INVALID", "Artifact metadata selector is invalid"));
    }
    Ok(Address {
        workspace_id,
        offset: range_parameter(offset.as_deref(), 0, 0, MAX_SAFE_INTEGER)?,
        length: range_parameter(length.as_deref(), ARTIFACT_READ_BYTES, 1, ARTIFACT_READ_BYTES)?,
        ranged: offset.is_some() || length.is_some(),
        manifest: metadata.is_some(),
        uri,
    })
}

impl Address {
    /// The artifact without selectors.
    fn content(&self) -> Url {
        let mut uri = self.uri.clone();
        uri.set_query(None);
        uri.set_fragment(None);
        uri
    }

    /// `artifactChunkMetadata`.
    fn metadata(&self, total: u64, offset: u64, returned: u64) -> Value {
        let end = offset + returned;
        let continuation = (end < total).then(|| {
            let mut uri = self.content();
            {
                let mut query = uri.query_pairs_mut();
                query.append_pair("offset", &end.to_string()).append_pair("length", &self.length.to_string());
                if self.manifest {
                    query.append_pair("metadata", "manifest");
                }
            }
            String::from(uri)
        });
        json!({ CHUNK_METADATA_KEY: {
            "version": 1,
            "unit": "byte",
            "totalSize": total,
            "returnedRange": { "offset": offset, "length": returned, "endExclusive": end },
            "complete": offset == 0 && returned == total,
            "continuationUri": continuation,
        } })
    }

    fn contents(&self, mime_type: &str, text: Option<String>, bytes: &[u8], metadata: Value) -> Value {
        let mut content = json!({ "uri": self.uri.as_str(), "mimeType": mime_type });
        match text {
            Some(text) => content["text"] = Value::String(text),
            None => content["blob"] = Value::String(base64(bytes)),
        }
        content["_meta"] = metadata;
        json!({ "contents": [content] })
    }
}

/// Reads one artifact, or its manifest with `metadata=manifest`.
pub fn read_artifact(uri: &str, resolver: &Resolver, principal: Option<&str>, registry: &Registry) -> Result<Value, ToolError> {
    let address = address(uri)?;
    let workspace = resolver.get(&address.workspace_id, principal)?.to_tool_workspace();
    let content_uri = String::from(address.content());
    let call = |operation: &str, range: Option<(u64, u64)>| {
        let mut request = json!({ "workspace": workspace, "uri": content_uri });
        if let Some((offset, length)) = range {
            request["range"] = json!({ "offset": offset, "length": length });
        }
        let response = registry
            .dispatch(operation, &OpContext::default(), &request, &[])
            .ok_or_else(|| ToolError::new("ENGINE_UNAVAILABLE", format!("The engine has no {operation}")))?;
        response.result.map(|result| (result, response.payload)).map_err(|failure| ToolError::from_value(&failure))
    };
    if address.manifest {
        let (mut described, _) = call("artifacts.describe", None)?;
        if let Some(described) = described.as_object_mut() {
            described.remove("path");
        }
        let manifest = format!("{}\n", canonical_json(&described)).into_bytes();
        let total = manifest.len() as u64;
        let start = address.offset.min(total);
        let end = total.min(start.saturating_add(address.length));
        let selected = &manifest[start as usize..end as usize];
        let whole = (start == 0 && end == total).then(|| String::from_utf8_lossy(selected).into_owned());
        return Ok(address.contents("application/json", whole, selected, address.metadata(total, start, end - start)));
    }
    let (mut found, mut bytes) = call("artifacts.read", Some((address.offset, address.length)))?;
    let total = |found: &Value| found.get("totalSize").and_then(Value::as_u64).unwrap_or_default();
    let mime_type = found.get("mimeType").and_then(Value::as_str).unwrap_or_default().to_owned();
    let size = total(&found);
    if is_whole_read_image(&mime_type) && !address.ranged && size > bytes.len() as u64 && size <= ARTIFACT_IMAGE_WHOLE_READ_BYTES {
        (found, bytes) = call("artifacts.read", None)?;
    }
    let size = total(&found);
    let start = address.offset.min(size);
    let textual = mime_type.starts_with("text/") || mime_type == "application/json" || mime_type == "image/svg+xml";
    let whole = start == 0 && bytes.len() as u64 == size;
    let text = if textual && whole { std::str::from_utf8(&bytes).ok().map(str::to_owned) } else { None };
    Ok(address.contents(&mime_type, text, &bytes, address.metadata(size, start, bytes.len() as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URI: &str = "hoi4-agent://workspace/w/artifact/aa/bb/plan.json";

    #[test]
    fn encodes_base64() {
        for (plain, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn refuses_addresses_and_selectors_the_typescript_reader_refuses() {
        for (uri, code) in [
            ("nonsense".to_owned(), "RESOURCE_URI_INVALID"),
            ("hoi4-agent://workspace/w/artifact/aa/bb".to_owned(), "RESOURCE_URI_INVALID"),
            ("https://workspace/w/artifact/aa/bb/plan.json".to_owned(), "RESOURCE_URI_INVALID"),
            (format!("{URI}#part"), "RESOURCE_URI_INVALID"),
            (format!("{URI}?other=1"), "RESOURCE_SELECTOR_INVALID"),
            (format!("{URI}?offset=1&offset=2"), "RESOURCE_SELECTOR_INVALID"),
            (format!("{URI}?offset=-1"), "ARTIFACT_RANGE_INVALID"),
            (format!("{URI}?length=0"), "ARTIFACT_RANGE_INVALID"),
            (format!("{URI}?length=1048577"), "ARTIFACT_RANGE_INVALID"),
            (format!("{URI}?metadata=all"), "ARTIFACT_METADATA_INVALID"),
        ] {
            assert_eq!(address(&uri).err().map(|failure| failure.code).as_deref(), Some(code), "{uri}");
        }
    }

    #[test]
    fn a_chunk_names_its_range_and_the_next_one() {
        let address = address(&format!("{URI}?offset=10&length=5")).unwrap_or_else(|failure| panic!("{failure:?}"));
        let metadata = address.metadata(100, 10, 5);
        let chunk = &metadata[CHUNK_METADATA_KEY];
        assert_eq!(chunk["returnedRange"], json!({ "offset": 10, "length": 5, "endExclusive": 15 }));
        assert_eq!(chunk["complete"], false);
        assert_eq!(chunk["continuationUri"], format!("{URI}?offset=15&length=5"));
        assert_eq!(address.metadata(15, 10, 5)[CHUNK_METADATA_KEY]["continuationUri"], Value::Null);
    }
}
