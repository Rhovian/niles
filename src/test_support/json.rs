pub fn json_field<'a>(value: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    value.pointer(path).expect("required JSON field")
}

pub fn set_json_field(value: &mut serde_json::Value, key: &str, field: serde_json::Value) {
    let object = value.as_object_mut().expect("JSON object");
    object.insert(key.into(), field);
}
