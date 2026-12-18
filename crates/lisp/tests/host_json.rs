use lisp_rs::Value;

#[test]
fn structured_json_and_text_agree_on_values_and_limits() {
    let mut data = serde_json::json!({"items":[null,true,-1,"a < b",{"name":"café"}]});
    assert_eq!(
        Value::from_json_value(&data).unwrap(),
        Value::from_json(&data.to_string()).unwrap()
    );
    for _ in 0..48 {
        data = serde_json::Value::Array(vec![data]);
    }
    for bad in [data, serde_json::json!(0.5), serde_json::json!(u64::MAX)] {
        assert!(Value::from_json_value(&bad).is_err());
        assert!(Value::from_json(&bad.to_string()).is_err());
    }
}

#[test]
fn wire_codec_and_host_agree_on_escapes_and_exact_numbers() {
    let text: String = (0..=127).filter_map(char::from_u32).collect();
    let sample = serde_json::json!({
        "猫 💬": [text, "\\", "\r\n", "\u{2028}", i64::MIN, i64::MAX, true, false, null],
        "nested": [{"": {}}, []]
    });
    let encoded = sample.to_string();
    let value = Value::from_json(&encoded).unwrap();
    assert_eq!(value, Value::from_json_value(&sample).unwrap());
    assert_eq!(value.to_json().unwrap(), encoded);
    for (offset, _) in encoded.char_indices() {
        assert!(Value::from_json(&encoded[..offset]).is_err());
    }
}
