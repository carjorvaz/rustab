use rustab_protocol::{
    decode_json, encode_frame, encode_json, read_frame, read_frame_buffered, read_json_frame,
    write_frame, write_json_frame, FrameDecoder, FramingMode, ProtocolError, RpcCall, RpcError,
    RpcRequest, RpcResponse, TabId, TabInfo, WindowId, FRAME_HEADER_LEN, MAX_EXTENSION_WRITE_LEN,
    MAX_IPC_MESSAGE_LEN,
};
use rustab_sim::{encode_orion_short_frame, sim_seeds, SimRng};
use serde_json::{Map, Value};
use std::io::{BufReader, Cursor};

fn generate_valid_json_payload(rng: &mut SimRng, idx: usize) -> Vec<u8> {
    let variant = rng.gen_range_usize(0, 6);
    match variant {
        0 => {
            let req = RpcRequest::with_id(
                rng.gen_range_u64(1, 1_000_000),
                RpcCall::OpenTab {
                    url: format!("https://example.test/{}/{}", idx, rng.gen_display_text(16)),
                    window_id: rng
                        .gen_bool(1, 2)
                        .then(|| WindowId(rng.gen_range_u64(1, 50))),
                    active: rng.gen_bool(1, 2).then(|| rng.gen_bool(1, 2)),
                    index: rng.gen_bool(1, 2).then(|| rng.gen_range_usize(0, 20)),
                },
            );
            serde_json::to_vec(&req).expect("serialize request")
        }
        1 => {
            let tab_count = rng.gen_range_usize(0, 6);
            let mut tabs = Vec::with_capacity(tab_count);
            for t in 0..tab_count {
                tabs.push(TabInfo {
                    id: TabId(100 + t as u64),
                    title: rng.gen_utf8_string(32),
                    url: format!("https://utf8.test/{}", rng.gen_display_text(20)),
                    active: t == 0,
                    window_id: WindowId(10),
                    index: t as i64,
                    pinned: rng.gen_bool(1, 3),
                });
            }
            let resp = RpcResponse::ok(rng.gen_range_u64(1, 100_000), tabs);
            serde_json::to_vec(&resp).expect("serialize response")
        }
        2 => {
            let resp: RpcResponse<Value> = RpcResponse::err(
                rng.gen_range_u64(1, 100_000),
                RpcError::from_message(format!(
                    "err \"{}\" \\ {{[}} {}",
                    rng.gen_utf8_string(18),
                    idx
                )),
            );
            serde_json::to_vec(&resp).expect("serialize error response")
        }
        3 => {
            let depth = rng.gen_range_usize(1, 24);
            let mut value = Value::String(format!("leaf-{} {}", idx, rng.gen_utf8_string(24)));
            for level in 0..depth {
                if level.is_multiple_of(2) {
                    let mut map = Map::new();
                    map.insert(format!("k{level}"), value);
                    map.insert("tricky".to_string(), Value::String("}\"\\{[".to_string()));
                    value = Value::Object(map);
                } else {
                    value = Value::Array(vec![
                        value,
                        Value::String("🦀日é\"\\}".to_string()),
                        Value::from(level as u64),
                    ]);
                }
            }
            serde_json::to_vec(&value).expect("serialize nested value")
        }
        4 => {
            let s = format!(
                "top-level-string {} \"\\{{[🦀日本語",
                rng.gen_utf8_string(20)
            );
            serde_json::to_vec(&s).expect("serialize json string")
        }
        5 => {
            let mut payload = Vec::new();
            payload.extend_from_slice(b"  \t\n");
            let obj = serde_json::json!({
                "id": idx + 1,
                "text": format!("escaped \\\" \\\\ {{}} [] {}", rng.gen_utf8_string(16))
            });
            payload.extend_from_slice(&serde_json::to_vec(&obj).expect("serialize json"));
            payload.extend_from_slice(b" \n");
            payload
        }
        _ => {
            let arr: Vec<Value> = (0..rng.gen_range_usize(0, 8))
                .map(|i| Value::String(format!("item-{i}-{}", rng.gen_utf8_string(12))))
                .collect();
            serde_json::to_vec(&arr).expect("serialize array")
        }
    }
}

fn push_with_random_chunks(
    decoder: &mut FrameDecoder,
    stream: &[u8],
    rng: &mut SimRng,
    seed: u64,
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut offset = 0;
    while offset < stream.len() {
        let remaining = stream.len() - offset;
        let max_chunk = match rng.gen_range_usize(0, 3) {
            0 => 1,
            1 => 4,
            2 => 37,
            _ => 512,
        }
        .min(remaining);
        let chunk_len = rng.gen_range_usize(1, max_chunk);
        let chunk = &stream[offset..offset + chunk_len];
        offset += chunk_len;
        let decoded = decoder.push(chunk).unwrap_or_else(|err| {
            panic!("seed={seed}: unexpected decode error at offset {offset}: {err}")
        });
        frames.extend(decoded);
    }
    frames
}

#[test]
fn differential_strict_vs_orion_lenient_valid_frames() {
    for seed in sim_seeds(64) {
        let mut rng = SimRng::new(seed);
        let frame_count = rng.gen_range_usize(1, 20);
        let mut expected_payloads = Vec::with_capacity(frame_count);
        let mut wire = Vec::new();

        for idx in 0..frame_count {
            let payload = generate_valid_json_payload(&mut rng, idx);
            let encoded = encode_frame(&payload, MAX_IPC_MESSAGE_LEN)
                .unwrap_or_else(|err| panic!("seed={seed}: encode_frame failed: {err}"));
            wire.extend_from_slice(&encoded);
            expected_payloads.push(payload);
        }

        let mut strict = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let mut lenient = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
        let mut rng_strict = SimRng::new(seed ^ 0xA5A5_1111);
        let mut rng_lenient = SimRng::new(seed ^ 0x5A5A_2222);

        let strict_frames = push_with_random_chunks(&mut strict, &wire, &mut rng_strict, seed);
        let lenient_frames = push_with_random_chunks(&mut lenient, &wire, &mut rng_lenient, seed);

        assert_eq!(
            strict_frames, expected_payloads,
            "seed={seed}: strict decoder output mismatch"
        );
        assert_eq!(
            lenient_frames, expected_payloads,
            "seed={seed}: OrionLenient decoder output mismatch"
        );
        assert!(strict.is_idle(), "seed={seed}: strict decoder not idle");
        assert!(lenient.is_idle(), "seed={seed}: lenient decoder not idle");
        assert_eq!(strict.buffered_bytes(), 0, "seed={seed}: strict leftover");
        assert_eq!(lenient.buffered_bytes(), 0, "seed={seed}: lenient leftover");

        let mut cursor = Cursor::new(&wire);
        let mut buffered = BufReader::with_capacity(13, Cursor::new(&wire));
        for (idx, expected) in expected_payloads.iter().enumerate() {
            let from_read = read_frame(&mut cursor, FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN)
                .unwrap_or_else(|err| {
                    panic!("seed={seed}: read_frame failed at frame {idx}: {err}")
                });
            let from_buf = read_frame_buffered(
                &mut buffered,
                FramingMode::OrionLenient,
                MAX_IPC_MESSAGE_LEN,
            )
            .unwrap_or_else(|err| {
                panic!("seed={seed}: read_frame_buffered failed at frame {idx}: {err}")
            });
            assert_eq!(&from_read, expected, "seed={seed}: read_frame mismatch");
            assert_eq!(
                &from_buf, expected,
                "seed={seed}: read_frame_buffered mismatch"
            );
        }
    }
}

#[test]
fn orion_short_utf8_length_recovery_seeded() {
    for seed in sim_seeds(64) {
        let mut rng = SimRng::new(seed);
        let frame_count = rng.gen_range_usize(1, 16);
        let mut expected = Vec::with_capacity(frame_count);
        let mut wire = Vec::new();

        for idx in 0..frame_count {
            let utf8_heavy = format!("🦀🚀日本語—éñΩ {} \\\"}}][{{", rng.gen_utf8_string(40));
            let payload = match idx % 3 {
                0 => serde_json::to_vec(&serde_json::json!({
                    "id": idx + 1,
                    "result": [{
                        "id": 100 + idx,
                        "title": utf8_heavy,
                        "url": "https://orion.test/🦀/日本語",
                        "active": true,
                        "window_id": 1,
                        "index": idx,
                        "pinned": false
                    }]
                }))
                .expect("serialize object"),
                1 => {
                    serde_json::to_vec(&vec![utf8_heavy, "🦀🦀🦀".to_string(), "日本".to_string()])
                        .expect("serialize array")
                }
                _ => serde_json::to_vec(&utf8_heavy).expect("serialize string"),
            };

            let short_framed = encode_orion_short_frame(&payload);
            let declared_len =
                u32::from_le_bytes(short_framed[..FRAME_HEADER_LEN].try_into().unwrap()) as usize;
            assert!(
                declared_len < payload.len(),
                "seed={seed}: expected short Orion header ({declared_len} < {})",
                payload.len()
            );

            wire.extend_from_slice(&short_framed);
            expected.push(payload);
        }

        let mut lenient = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
        let recovered = push_with_random_chunks(&mut lenient, &wire, &mut rng, seed);
        assert_eq!(
            recovered, expected,
            "seed={seed}: OrionLenient failed to recover short UTF-8 frames"
        );
        assert!(
            lenient.is_idle(),
            "seed={seed}: decoder not idle after recovery"
        );
        assert_eq!(lenient.buffered_bytes(), 0);
    }
}

#[test]
fn orion_large_utf8_recovery_is_linear() {
    let repeated = "🦀日本語é—\\\"{}".repeat(4000);
    let payload = serde_json::to_vec(&serde_json::json!({
        "id": 42,
        "result": { "blob": repeated }
    }))
    .expect("serialize large utf8 json");
    assert!(payload.len() > 80_000);

    let wire = encode_orion_short_frame(&payload);
    let declared_len = u32::from_le_bytes(wire[..4].try_into().unwrap()) as usize;
    assert!(declared_len < payload.len());
    assert!(payload.len() <= declared_len * 4);

    let mut decoder = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
    let mut recovered = Vec::new();
    for chunk in wire.chunks(257) {
        recovered.extend(decoder.push(chunk).expect("large Orion recovery succeeds"));
    }
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0], payload);
    assert!(decoder.is_idle());
}

#[test]
fn size_limits_extension_write_vs_ipc_message() {
    let exact_ext_limit = vec![b'a'; MAX_EXTENSION_WRITE_LEN];
    let encoded_exact = encode_frame(&exact_ext_limit, MAX_EXTENSION_WRITE_LEN)
        .expect("exact 1 MiB payload succeeds");
    assert_eq!(
        encoded_exact.len(),
        FRAME_HEADER_LEN + MAX_EXTENSION_WRITE_LEN
    );

    let over_ext_limit = vec![b'a'; MAX_EXTENSION_WRITE_LEN + 1];
    let err = encode_frame(&over_ext_limit, MAX_EXTENSION_WRITE_LEN)
        .expect_err("1 MiB + 1 payload must fail");
    assert!(matches!(
        err,
        ProtocolError::MessageTooLarge {
            len,
            max: MAX_EXTENSION_WRITE_LEN
        } if len == MAX_EXTENSION_WRITE_LEN + 1
    ));

    let large_title = "A".repeat(1_500_000);
    let large_json = serde_json::to_vec(&serde_json::json!({
        "id": 1,
        "result": [{ "title": large_title }]
    }))
    .expect("serialize >1 MiB json");
    assert!(large_json.len() > MAX_EXTENSION_WRITE_LEN);
    assert!(large_json.len() < MAX_IPC_MESSAGE_LEN);

    assert!(matches!(
        encode_frame(&large_json, MAX_EXTENSION_WRITE_LEN),
        Err(ProtocolError::MessageTooLarge {
            max: MAX_EXTENSION_WRITE_LEN,
            ..
        })
    ));

    let framed = encode_frame(&large_json, MAX_IPC_MESSAGE_LEN).expect(">1 MiB IPC frame encodes");
    for mode in [FramingMode::Strict, FramingMode::OrionLenient] {
        let mut decoder = FrameDecoder::new(mode, MAX_IPC_MESSAGE_LEN);
        let mut out = Vec::new();
        for chunk in framed.chunks(8192) {
            out.extend(decoder.push(chunk).expect(">1 MiB IPC frame decodes"));
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], large_json);
    }

    let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
    let too_large_header = ((MAX_IPC_MESSAGE_LEN + 1) as u32).to_le_bytes();
    let err = decoder
        .push(&too_large_header)
        .expect_err("MAX_IPC_MESSAGE_LEN + 1 header must fail");
    assert!(matches!(
        err,
        ProtocolError::MessageTooLarge {
            len,
            max: MAX_IPC_MESSAGE_LEN
        } if len == MAX_IPC_MESSAGE_LEN + 1
    ));
}

#[test]
fn sixty_four_mib_header_dos_does_not_preallocate_or_oom() {
    let header = (MAX_IPC_MESSAGE_LEN as u32).to_le_bytes();
    let snippet = b"{\"id\":1,";
    let mut decoders = Vec::with_capacity(1000);

    for i in 0..1000usize {
        let mode = if i.is_multiple_of(2) {
            FramingMode::Strict
        } else {
            FramingMode::OrionLenient
        };
        let mut decoder = FrameDecoder::new(mode, MAX_IPC_MESSAGE_LEN);
        let frames = decoder
            .push(&header)
            .expect("64 MiB header alone is accepted without preallocation");
        assert!(frames.is_empty());
        let frames = decoder
            .push(snippet)
            .expect("small prefix after 64 MiB header does not OOM");
        assert!(frames.is_empty());
        assert_eq!(decoder.buffered_bytes(), FRAME_HEADER_LEN + snippet.len());
        assert!(decoder.next_read_hint() <= 8192);
        decoders.push(decoder);
    }

    assert_eq!(decoders.len(), 1000);

    let mut huge_decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
    let err = huge_decoder
        .push(&u32::MAX.to_le_bytes())
        .expect_err("u32::MAX header rejected immediately");
    assert!(matches!(
        err,
        ProtocolError::MessageTooLarge {
            max: MAX_IPC_MESSAGE_LEN,
            ..
        }
    ));
}

#[test]
fn fail_closed_stream_corrupted_on_every_error_class() {
    let mut zero_dec = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
    assert!(matches!(
        zero_dec.push(&0u32.to_le_bytes()),
        Err(ProtocolError::EmptyMessage)
    ));
    assert_eq!(zero_dec.next_read_hint(), 0);
    assert_eq!(zero_dec.buffered_bytes(), 0);
    assert!(matches!(
        zero_dec.push(&encode_frame(b"{}", 1024).unwrap()),
        Err(ProtocolError::StreamCorrupted)
    ));
    assert!(matches!(
        zero_dec.push_one(b"x"),
        Err(ProtocolError::StreamCorrupted)
    ));

    let mut recovery_dec = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
    let mut recovery_wire = Vec::new();
    recovery_wire.extend_from_slice(&4u32.to_le_bytes());
    recovery_wire.extend_from_slice(b"{\"a\":\"");
    recovery_wire.extend_from_slice(&[b'x'; 20]);
    recovery_wire.extend_from_slice(b"\"}");
    assert!(matches!(
        recovery_dec.push(&recovery_wire),
        Err(ProtocolError::FrameRecoveryLimitExceeded {
            declared_len: 4,
            limit: 16
        })
    ));
    assert!(matches!(
        recovery_dec.push(b"{}"),
        Err(ProtocolError::StreamCorrupted)
    ));

    let mut max_depth_ok = String::new();
    for _ in 0..128 {
        max_depth_ok.push('[');
    }
    for _ in 0..128 {
        max_depth_ok.push(']');
    }
    let ok_depth_wire = encode_frame(max_depth_ok.as_bytes(), MAX_IPC_MESSAGE_LEN).unwrap();
    let mut ok_depth_dec = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
    let frames = ok_depth_dec
        .push(&ok_depth_wire)
        .expect("depth 128 must succeed");
    assert_eq!(frames, vec![max_depth_ok.into_bytes()]);

    let mut too_deep = String::new();
    for _ in 0..129 {
        too_deep.push('[');
    }
    for _ in 0..129 {
        too_deep.push(']');
    }
    let deep_wire = encode_frame(too_deep.as_bytes(), MAX_IPC_MESSAGE_LEN).unwrap();
    let mut depth_dec = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
    assert!(matches!(
        depth_dec.push(&deep_wire),
        Err(ProtocolError::InvalidJson(_))
    ));
    assert!(matches!(
        depth_dec.push(b"{}"),
        Err(ProtocolError::StreamCorrupted)
    ));

    let malformed_cases: &[&[u8]] = &[
        b"{]",
        b"[}",
        b"{invalid}",
        b"{}{}",
        b"   ",
        b"tru",
        b"{\"a\":1,}",
    ];
    for &case in malformed_cases {
        let mut dec = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
        let wire = encode_frame(case, MAX_IPC_MESSAGE_LEN).unwrap();
        assert!(
            matches!(dec.push(&wire), Err(ProtocolError::InvalidJson(_))),
            "expected InvalidJson for {:?}",
            String::from_utf8_lossy(case)
        );
        assert!(matches!(
            dec.push(&encode_frame(b"{}", 1024).unwrap()),
            Err(ProtocolError::StreamCorrupted)
        ));
    }

    let mut recovery_malformed = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
    let mut bad_recovery_wire = Vec::new();
    bad_recovery_wire.extend_from_slice(&4u32.to_le_bytes());
    bad_recovery_wire.extend_from_slice(b"{\"a\":1,}");
    assert!(matches!(
        recovery_malformed.push(&bad_recovery_wire),
        Err(ProtocolError::InvalidJson(_))
    ));
    assert!(matches!(
        recovery_malformed.push(b"{}"),
        Err(ProtocolError::StreamCorrupted)
    ));
}

#[test]
fn sync_codec_roundtrip_and_eof_errors() {
    assert!(matches!(
        encode_frame(&[], MAX_EXTENSION_WRITE_LEN),
        Err(ProtocolError::EmptyMessage)
    ));

    let req = RpcRequest::with_id(77, RpcCall::ListWindows);
    let mut buf = Vec::new();
    write_json_frame(&mut buf, &req, MAX_EXTENSION_WRITE_LEN).expect("write_json_frame");

    let mut reader = Cursor::new(&buf);
    let decoded: RpcRequest =
        read_json_frame(&mut reader, FramingMode::Strict, MAX_IPC_MESSAGE_LEN)
            .expect("read_json_frame");
    assert_eq!(decoded, req);

    let encoded = encode_json(&req, MAX_IPC_MESSAGE_LEN).expect("encode_json");
    assert_eq!(encoded, buf);
    let frame = read_frame(
        &mut Cursor::new(&encoded),
        FramingMode::Strict,
        MAX_IPC_MESSAGE_LEN,
    )
    .expect("read_frame");
    let decoded_again: RpcRequest = decode_json(&frame).expect("decode_json");
    assert_eq!(decoded_again, req);

    let mut write_buf = Vec::new();
    write_frame(&mut write_buf, b"{\"ok\":true}", MAX_EXTENSION_WRITE_LEN).expect("write_frame");
    assert_eq!(
        read_frame_buffered(
            &mut BufReader::new(Cursor::new(&write_buf)),
            FramingMode::Strict,
            MAX_IPC_MESSAGE_LEN
        )
        .expect("read_frame_buffered"),
        b"{\"ok\":true}"
    );

    let truncated = &buf[..buf.len() - 1];
    assert!(matches!(
        read_frame(
            &mut Cursor::new(truncated),
            FramingMode::Strict,
            MAX_IPC_MESSAGE_LEN
        ),
        Err(ProtocolError::UnexpectedEof)
    ));
    assert!(matches!(
        read_frame_buffered(
            &mut BufReader::new(Cursor::new(truncated)),
            FramingMode::Strict,
            MAX_IPC_MESSAGE_LEN
        ),
        Err(ProtocolError::UnexpectedEof)
    ));
}
