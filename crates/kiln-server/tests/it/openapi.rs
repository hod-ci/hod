//! The committed OpenAPI document matches the code.

#[test]
fn committed_openapi_document_is_current() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/openapi.json");
    let committed = std::fs::read_to_string(path).unwrap_or_default();
    let generated = kiln_server::api::openapi_json();
    assert!(
        committed == generated,
        "api/openapi.json is out of date with the API's code: run `just openapi` and commit it"
    );
}
