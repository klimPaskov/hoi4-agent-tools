//! `hoi4.localisation_write`: the whole plan of one call, as the engine operation
//! `localisation_write.plan`.
//!
//! Ported from `src/hoi4_agent_tools/localisation/write-plan.ts` and the summary of
//! `write-operations.ts`. It reads the localisation of the mod and of the layers below it, and
//! writes nothing: the answer is the planned files, their bytes before and after, and the bounded
//! tool data. The caller applies the files as one transaction.

mod diff;
mod format;
mod plan;
#[cfg(test)]
mod tests;

use hoi4_core::ops::{OpContext, OpResponse};
use serde_json::{Value, json};

/// The request body is the input of [`plan::Request`]. The answer's result is `{ "planBytes": n }`;
/// its payload is `n` bytes of the plan's JSON (it can pass the header line limit), then for each
/// planned file its bytes after the edit and, for an existing file, its bytes before.
pub fn plan_op(_: &OpContext, request: &Value, _: &[u8]) -> OpResponse {
    let request = match serde_json::from_value::<plan::Request>(request.clone()) {
        Ok(request) => request,
        Err(error) => return OpResponse::error("invalid_request", format!("The write request is malformed: {error}")),
    };
    match plan::answer(&request) {
        Ok((plan, files)) => {
            let mut payload = plan.to_string().into_bytes();
            let plan_bytes = payload.len();
            payload.extend(files);
            OpResponse::ok_with_payload(json!({ "planBytes": plan_bytes }), payload)
        }
        Err(error) => OpResponse { result: Err(error.to_json()), payload: Vec::new() },
    }
}
