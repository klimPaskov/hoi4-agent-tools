//! The engine operation `decision.inspect`.
//!
//! New in the port, adapted from no TypeScript file. The TypeScript `DecisionAnalyzer` keeps the
//! scan, the proposed-source overlay, the AI weight analysis, the report artifact and the result;
//! this operation answers the part in between (`inspect` of this crate).
//!
//! Request: the fields of [`InspectRequest`] (`mode`, `id`, `scenarios`, `baseline`, `proposed`,
//! `expectedRevision`). The files of `baseline` are read from their absolute paths, as in
//! `probability.*`. A file of `proposed` that is not on disk (an overlay file) carries its bytes
//! in the request payload: `payloadSlices` lists `{ snapshot: "proposed", index, offset, length }`
//! for each such file, and the file's `sha256` must match them.
//!
//! Answer: the [`InspectOutput`] as JSON. A refusal keeps the TypeScript service error code.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::ops::{OpResponse, Registry};
use serde::Deserialize;
use serde_json::{Value, json};

use hoi4_conditions::shared::{Shared, with_shared};

use crate::{InspectRequest, inspect_with};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PayloadSlice {
    index: usize,
    offset: usize,
    length: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    #[serde(flatten)]
    request: InspectRequest,
    #[serde(default)]
    payload_slices: Vec<PayloadSlice>,
}

/// Removes the framing fields. The decision id travels as `decisionId`, because the framing `id`
/// (the request number) replaces a body field of that name.
fn strip_framing(request: &Value) -> Value {
    let mut fields = request.clone();
    if let Some(map) = fields.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            map.remove(framing);
        }
        if let Some(decision) = map.remove("decisionId") {
            map.insert("id".to_string(), decision);
        }
    }
    fields
}

fn run(request: &Value, payload: &[u8], shared: &Shared<'_>) -> OpResponse {
    let mut wire: Wire = match serde_json::from_value(strip_framing(request)) {
        Ok(wire) => wire,
        Err(error) => return OpResponse::error("invalid_request", format!("invalid decision.inspect request: {error}")),
    };
    for slice in &wire.payload_slices {
        let Some(bytes) = payload.get(slice.offset..slice.offset.saturating_add(slice.length)) else {
            return OpResponse::error("invalid_request", "a payload slice of decision.inspect lies outside the payload");
        };
        let Some(file) = wire.request.proposed.as_mut().and_then(|proposed| proposed.files.get_mut(slice.index)) else {
            return OpResponse::error("invalid_request", "a payload slice of decision.inspect names no proposed file");
        };
        if sha256_hex(bytes) != file.sha256 {
            return OpResponse::error("invalid_request", format!("the payload bytes of {} do not match its sha256", file.display_path));
        }
        file.bytes = bytes.to_vec();
    }
    match inspect_with(&wire.request, Some(shared)) {
        Ok(output) => match serde_json::to_value(&output) {
            Ok(value) => match serde_json::to_vec(&value) {
                Ok(bytes) => OpResponse::ok_with_payload(json!({ "format": "json" }), bytes),
                Err(error) => OpResponse::error("internal", error.to_string()),
            },
            Err(error) => OpResponse::error("internal", error.to_string()),
        },
        Err(refusal) => {
            let mut error = json!({ "code": refusal.code, "message": refusal.message });
            for (key, value) in refusal.details.into_iter().flatten() {
                if key != "code" && key != "message" {
                    error[key] = value;
                }
            }
            OpResponse { result: Err(error), payload: Vec::new() }
        }
    }
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("decision.inspect", |_, request, payload| {
        let (request, payload) = (request.clone(), payload.to_vec());
        with_shared(move |shared| run(&request, &payload, shared))
    });
}
