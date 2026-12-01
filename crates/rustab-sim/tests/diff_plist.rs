use rustab_cli::{
    parse_orion_current_session_state, parse_orion_synced_snapshot, parse_plist, PlistDate,
    PlistError, PlistValue, SyncedSource, MAX_NESTING_DEPTH,
};
use rustab_sim::{sim_seeds, SimRng};
use std::collections::BTreeMap;
use std::path::Path;

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn write_xml_value(out: &mut String, value: &PlistValue) {
    match value {
        PlistValue::Null => panic!("XML plist cannot encode Null"),
        PlistValue::Boolean(true) => out.push_str("<true/>"),
        PlistValue::Boolean(false) => out.push_str("<false/>"),
        PlistValue::Integer(v) => {
            out.push_str("<integer>");
            out.push_str(&v.to_string());
            out.push_str("</integer>");
        }
        PlistValue::Real(v) => {
            out.push_str("<real>");
            if v.is_nan() {
                out.push_str("nan");
            } else if *v == f64::INFINITY {
                out.push_str("inf");
            } else if *v == f64::NEG_INFINITY {
                out.push_str("-inf");
            } else {
                out.push_str(&format!("{v:.17}"));
            }
            out.push_str("</real>");
        }
        PlistValue::Date(d) => {
            out.push_str("<date>");
            out.push_str(&d.to_xml_format());
            out.push_str("</date>");
        }
        PlistValue::Data(bytes) => {
            out.push_str("<data>");
            out.push_str(&encode_base64(bytes));
            out.push_str("</data>");
        }
        PlistValue::String(s) => {
            out.push_str("<string>");
            out.push_str(&xml_escape(s));
            out.push_str("</string>");
        }
        PlistValue::Uid(uid) => {
            out.push_str("<dict><key>CF$UID</key><integer>");
            out.push_str(&uid.to_string());
            out.push_str("</integer></dict>");
        }
        PlistValue::Array(items) => {
            if items.is_empty() {
                out.push_str("<array/>");
            } else {
                out.push_str("<array>");
                for item in items {
                    write_xml_value(out, item);
                }
                out.push_str("</array>");
            }
        }
        PlistValue::Dictionary(map) => {
            if map.is_empty() {
                out.push_str("<dict/>");
            } else {
                out.push_str("<dict>");
                for (key, val) in map {
                    out.push_str("<key>");
                    out.push_str(&xml_escape(key));
                    out.push_str("</key>");
                    write_xml_value(out, val);
                }
                out.push_str("</dict>");
            }
        }
    }
}

fn encode_xml_plist(value: &PlistValue) -> Vec<u8> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n",
    );
    write_xml_value(&mut out, value);
    out.push_str("\n</plist>\n");
    out.into_bytes()
}

enum FlatObj {
    Null,
    Bool(bool),
    Int(i128),
    Real(f64),
    Date(f64),
    Data(Vec<u8>),
    Str(String),
    Uid(u64),
    Array(Vec<usize>),
    Dict(Vec<(usize, usize)>),
}

fn flatten_value(value: &PlistValue, objects: &mut Vec<FlatObj>) -> usize {
    match value {
        PlistValue::Null => push_obj(objects, FlatObj::Null),
        PlistValue::Boolean(b) => push_obj(objects, FlatObj::Bool(*b)),
        PlistValue::Integer(n) => push_obj(objects, FlatObj::Int(*n)),
        PlistValue::Real(r) => push_obj(objects, FlatObj::Real(*r)),
        PlistValue::Date(d) => push_obj(objects, FlatObj::Date(d.apple_epoch_secs())),
        PlistValue::Data(bytes) => push_obj(objects, FlatObj::Data(bytes.clone())),
        PlistValue::String(s) => push_obj(objects, FlatObj::Str(s.clone())),
        PlistValue::Uid(u) => push_obj(objects, FlatObj::Uid(*u)),
        PlistValue::Array(items) => {
            let slot = push_obj(objects, FlatObj::Array(Vec::new()));
            let mut refs = Vec::with_capacity(items.len());
            for item in items {
                refs.push(flatten_value(item, objects));
            }
            objects[slot] = FlatObj::Array(refs);
            slot
        }
        PlistValue::Dictionary(map) => {
            let slot = push_obj(objects, FlatObj::Dict(Vec::new()));
            let mut pairs = Vec::with_capacity(map.len());
            for (k, v) in map {
                let k_idx = push_obj(objects, FlatObj::Str(k.clone()));
                let v_idx = flatten_value(v, objects);
                pairs.push((k_idx, v_idx));
            }
            objects[slot] = FlatObj::Dict(pairs);
            slot
        }
    }
}

fn push_obj(objects: &mut Vec<FlatObj>, obj: FlatObj) -> usize {
    let idx = objects.len();
    objects.push(obj);
    idx
}

fn write_be_int_sized(out: &mut Vec<u8>, value: usize, width: u8) {
    match width {
        1 => out.push(value as u8),
        2 => out.extend_from_slice(&(value as u16).to_be_bytes()),
        4 => out.extend_from_slice(&(value as u32).to_be_bytes()),
        8 => out.extend_from_slice(&(value as u64).to_be_bytes()),
        _ => unreachable!(),
    }
}

fn write_bplist_int(out: &mut Vec<u8>, value: i128) {
    if (0..=u8::MAX as i128).contains(&value) {
        out.push(0x10);
        out.push(value as u8);
    } else if (0..=u16::MAX as i128).contains(&value) {
        out.push(0x11);
        out.extend_from_slice(&(value as u16).to_be_bytes());
    } else if (0..=u32::MAX as i128).contains(&value) {
        out.push(0x12);
        out.extend_from_slice(&(value as u32).to_be_bytes());
    } else if (i64::MIN as i128..=i64::MAX as i128).contains(&value) {
        out.push(0x13);
        out.extend_from_slice(&(value as i64).to_be_bytes());
    } else {
        out.push(0x14);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

fn write_bplist_marker_and_count(out: &mut Vec<u8>, tag: u8, count: usize) {
    if count < 15 {
        out.push((tag << 4) | (count as u8));
    } else {
        out.push((tag << 4) | 0x0F);
        write_bplist_int(out, count as i128);
    }
}

fn min_width(max_val: usize) -> u8 {
    if max_val <= u8::MAX as usize {
        1
    } else if max_val <= u16::MAX as usize {
        2
    } else if max_val <= u32::MAX as usize {
        4
    } else {
        8
    }
}

fn encode_bplist00(value: &PlistValue) -> Vec<u8> {
    let mut objects = Vec::new();
    let top = flatten_value(value, &mut objects);
    let ref_size = min_width(objects.len());

    let mut out = Vec::new();
    out.extend_from_slice(b"bplist00");
    let mut offsets = Vec::with_capacity(objects.len());

    for obj in &objects {
        offsets.push(out.len());
        match obj {
            FlatObj::Null => out.push(0x00),
            FlatObj::Bool(false) => out.push(0x08),
            FlatObj::Bool(true) => out.push(0x09),
            FlatObj::Int(v) => write_bplist_int(&mut out, *v),
            FlatObj::Real(r) => {
                out.push(0x23);
                out.extend_from_slice(&r.to_be_bytes());
            }
            FlatObj::Date(secs) => {
                out.push(0x33);
                out.extend_from_slice(&secs.to_be_bytes());
            }
            FlatObj::Data(bytes) => {
                write_bplist_marker_and_count(&mut out, 0x4, bytes.len());
                out.extend_from_slice(bytes);
            }
            FlatObj::Str(s) => {
                if s.is_ascii() {
                    write_bplist_marker_and_count(&mut out, 0x5, s.len());
                    out.extend_from_slice(s.as_bytes());
                } else {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    write_bplist_marker_and_count(&mut out, 0x6, units.len());
                    for unit in units {
                        out.extend_from_slice(&unit.to_be_bytes());
                    }
                }
            }
            FlatObj::Uid(uid) => {
                let bytes = uid.to_be_bytes();
                let first_nonzero = bytes.iter().position(|&b| b != 0).unwrap_or(7);
                let slice = &bytes[first_nonzero..];
                out.push(0x80 | ((slice.len() - 1) as u8));
                out.extend_from_slice(slice);
            }
            FlatObj::Array(refs) => {
                write_bplist_marker_and_count(&mut out, 0xA, refs.len());
                for &r in refs {
                    write_be_int_sized(&mut out, r, ref_size);
                }
            }
            FlatObj::Dict(pairs) => {
                write_bplist_marker_and_count(&mut out, 0xD, pairs.len());
                for &(k, _) in pairs {
                    write_be_int_sized(&mut out, k, ref_size);
                }
                for &(_, v) in pairs {
                    write_be_int_sized(&mut out, v, ref_size);
                }
            }
        }
    }

    let offset_table_offset = out.len();
    let offset_int_size = min_width(offset_table_offset);
    for offset in offsets {
        write_be_int_sized(&mut out, offset, offset_int_size);
    }

    out.extend_from_slice(&[0u8; 6]);
    out.push(offset_int_size);
    out.push(ref_size);
    out.extend_from_slice(&(objects.len() as u64).to_be_bytes());
    out.extend_from_slice(&(top as u64).to_be_bytes());
    out.extend_from_slice(&(offset_table_offset as u64).to_be_bytes());
    out
}

fn assert_plist_equiv(actual: &PlistValue, expected: &PlistValue, ctx: &str) {
    match (actual, expected) {
        (PlistValue::Null, PlistValue::Null) => {}
        (PlistValue::Boolean(a), PlistValue::Boolean(b)) => assert_eq!(a, b, "{ctx}"),
        (PlistValue::Integer(a), PlistValue::Integer(b)) => assert_eq!(a, b, "{ctx}"),
        (PlistValue::Real(a), PlistValue::Real(b)) => {
            if a.is_nan() && b.is_nan() {
                return;
            }
            let diff = (a - b).abs();
            let scale = a.abs().max(b.abs()).max(1.0);
            assert!(
                diff <= scale * 1e-12,
                "{ctx}: real mismatch actual={a:?} expected={b:?}"
            );
        }
        (PlistValue::Date(a), PlistValue::Date(b)) => {
            assert_eq!(a.to_xml_format(), b.to_xml_format(), "{ctx}: date xml");
            assert!(
                (a.apple_epoch_secs() - b.apple_epoch_secs()).abs() < 1e-6,
                "{ctx}: date secs actual={} expected={}",
                a.apple_epoch_secs(),
                b.apple_epoch_secs()
            );
        }
        (PlistValue::Data(a), PlistValue::Data(b)) => assert_eq!(a, b, "{ctx}"),
        (PlistValue::String(a), PlistValue::String(b)) => assert_eq!(a, b, "{ctx}"),
        (PlistValue::Uid(a), PlistValue::Uid(b)) => assert_eq!(a, b, "{ctx}"),
        (PlistValue::Array(a), PlistValue::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{ctx}: array len");
            for (idx, (left, right)) in a.iter().zip(b.iter()).enumerate() {
                assert_plist_equiv(left, right, &format!("{ctx}[{idx}]"));
            }
        }
        (PlistValue::Dictionary(a), PlistValue::Dictionary(b)) => {
            assert_eq!(a.len(), b.len(), "{ctx}: dict len");
            for (k, exp_v) in b {
                let act_v = a
                    .get(k)
                    .unwrap_or_else(|| panic!("{ctx}: missing key {k:?}"));
                assert_plist_equiv(act_v, exp_v, &format!("{ctx}.{k}"));
            }
        }
        _ => panic!("{ctx}: variant mismatch actual={actual:?} expected={expected:?}"),
    }
}

fn gen_string(rng: &mut SimRng) -> String {
    let presets = [
        "",
        " ",
        "  leading & trailing  \n\t ",
        "a < b & c > d \"quoted\" 'single'",
        "日本語タブ 🚀 — café — Ελληνικά — 🎉🔥✨",
        "Привет мир 🌍 — 한국어 탭",
        "https://example.test/search?q=1&b=2#frag",
        "long-ascii-string-exceeding-fifteen-bytes-for-extended-length",
        "長いUTF16文字列テスト🚀🔥✨🎯🌈🍎🦀💻📚🎵",
        "$null",
        "window",
    ];
    if rng.gen_bool(1, 2) {
        return (*rng.choose(&presets).unwrap()).to_string();
    }
    let len = rng.gen_range_usize(0, 32);
    let alphabet = [
        'a', 'Z', '0', ' ', '\t', '\n', '&', '<', '>', '"', '\'', 'é', '日', '🚀', '🦀',
    ];
    let mut s = String::with_capacity(len);
    for _ in 0..len {
        s.push(*rng.choose(&alphabet).unwrap());
    }
    s
}

fn gen_int(rng: &mut SimRng) -> i128 {
    let edge = [
        0i128,
        1,
        -1,
        42,
        127,
        128,
        255,
        256,
        32_767,
        65_535,
        65_536,
        -32_768,
        i32::MIN as i128,
        i32::MAX as i128,
        u32::MAX as i128,
        i64::MIN as i128,
        i64::MAX as i128,
        (i64::MAX as i128) + 1,
        u64::MAX as i128,
    ];
    if rng.gen_bool(2, 3) {
        *rng.choose(&edge).unwrap()
    } else {
        (rng.next_u64() as i64) as i128
    }
}

fn gen_date(rng: &mut SimRng) -> PlistDate {
    let known = [
        "1970-01-01T00:00:00Z",
        "1999-12-31T23:59:59Z",
        "2000-02-29T12:34:56Z",
        "2001-01-01T00:00:00Z",
        "2024-02-29T00:00:00Z",
        "2026-01-02T03:04:05Z",
        "2038-01-19T03:14:07Z",
        "2099-12-31T23:59:59Z",
    ];
    if rng.gen_bool(1, 2) {
        PlistDate::parse_xml_format(rng.choose(&known).unwrap()).unwrap()
    } else {
        let secs = (rng.gen_range_u64(0, 3_000_000_000) as i64 - 1_000_000_000) as f64;
        PlistDate::from_apple_epoch_secs(secs).unwrap()
    }
}

fn gen_plist_value(rng: &mut SimRng, depth: usize, allow_null: bool) -> PlistValue {
    let kind = if depth >= 3 {
        rng.gen_range_usize(0, 6)
    } else {
        rng.gen_range_usize(0, 9)
    };

    match kind {
        0 => PlistValue::Boolean(rng.gen_bool(1, 2)),
        1 => PlistValue::Integer(gen_int(rng)),
        2 => {
            let reals = [
                0.0,
                -0.0,
                0.5,
                -0.125,
                1.5,
                std::f64::consts::PI,
                -1e12,
                42.25,
            ];
            PlistValue::Real(*rng.choose(&reals).unwrap())
        }
        3 => PlistValue::Date(gen_date(rng)),
        4 => {
            let len = rng.gen_range_usize(0, 48);
            let mut bytes = Vec::with_capacity(len);
            for _ in 0..len {
                bytes.push((rng.next_u64() & 0xFF) as u8);
            }
            PlistValue::Data(bytes)
        }
        5 => PlistValue::String(gen_string(rng)),
        6 => {
            if allow_null && rng.gen_bool(1, 3) {
                PlistValue::Null
            } else {
                PlistValue::Uid(rng.gen_range_u64(0, 100_000))
            }
        }
        7 | 8 => {
            let max_items = if depth == 0 { 18 } else { 4 };
            let count = rng.gen_range_usize(0, max_items);
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(gen_plist_value(rng, depth + 1, allow_null));
            }
            PlistValue::Array(items)
        }
        _ => {
            let max_entries = if depth == 0 { 16 } else { 4 };
            let count = rng.gen_range_usize(0, max_entries);
            let mut map = BTreeMap::new();
            for idx in 0..count {
                let mut key = format!("k{idx}_{}", gen_string(rng));
                if key == "CF$UID" {
                    key.push('_');
                }
                let val = gen_plist_value(rng, depth + 1, allow_null);
                map.insert(key, val);
            }
            PlistValue::Dictionary(map)
        }
    }
}

fn build_ns_keyed_archiver_sample(seed: u64) -> PlistValue {
    let mut top = BTreeMap::new();
    top.insert("root".to_string(), PlistValue::Uid(1));

    let mut root_obj = BTreeMap::new();
    root_obj.insert("$class".to_string(), PlistValue::Uid(3));
    root_obj.insert("title".to_string(), PlistValue::Uid(2));
    root_obj.insert("seed".to_string(), PlistValue::Integer(i128::from(seed)));

    let mut class_obj = BTreeMap::new();
    class_obj.insert(
        "$classname".to_string(),
        PlistValue::String("OrionSyncedTab".to_string()),
    );
    class_obj.insert(
        "$classes".to_string(),
        PlistValue::Array(vec![
            PlistValue::String("OrionSyncedTab".to_string()),
            PlistValue::String("NSObject".to_string()),
        ]),
    );

    let mut archive = BTreeMap::new();
    archive.insert(
        "$archiver".to_string(),
        PlistValue::String("NSKeyedArchiver".to_string()),
    );
    archive.insert("$version".to_string(), PlistValue::Integer(100_000));
    archive.insert("$top".to_string(), PlistValue::Dictionary(top));
    archive.insert(
        "$objects".to_string(),
        PlistValue::Array(vec![
            PlistValue::String("$null".to_string()),
            PlistValue::Dictionary(root_obj),
            PlistValue::String(format!("NSKeyed Tab 🚀 #{seed} <a & b>")),
            PlistValue::Dictionary(class_obj),
        ]),
    );
    PlistValue::Dictionary(archive)
}

fn build_orion_synced_snapshot_sample(seed: u64) -> PlistValue {
    let mut win_info = BTreeMap::new();
    win_info.insert(
        "name".to_string(),
        PlistValue::String(format!("Orion Window 🚀 {seed}")),
    );
    win_info.insert(
        "namedWindowID".to_string(),
        PlistValue::String(format!("nw-{seed}")),
    );

    let mut tab = BTreeMap::new();
    tab.insert(
        "iCloudTabIdentifier".to_string(),
        PlistValue::String(format!("icloud-{seed}")),
    );
    tab.insert(
        "title".to_string(),
        PlistValue::String(format!("Synced & <Tab> #{seed} 日本語")),
    );
    tab.insert(
        "url".to_string(),
        PlistValue::String(format!("https://orion.test/tab/{seed}?a=1&b=2")),
    );
    tab.insert(
        "lastDeviceID".to_string(),
        PlistValue::String("macbook-pro".to_string()),
    );
    tab.insert(
        "isPinned".to_string(),
        PlistValue::Boolean(seed.is_multiple_of(2)),
    );
    tab.insert(
        "lastSynced".to_string(),
        PlistValue::Date(PlistDate::parse_xml_format("2026-01-02T03:04:05Z").unwrap()),
    );
    tab.insert(
        "modified".to_string(),
        PlistValue::Date(PlistDate::parse_xml_format("2025-12-31T23:59:59Z").unwrap()),
    );

    let mut entry = BTreeMap::new();
    entry.insert("windowInfo".to_string(), PlistValue::Dictionary(win_info));
    entry.insert(
        "tabsInfo".to_string(),
        PlistValue::Array(vec![PlistValue::Dictionary(tab)]),
    );
    PlistValue::Array(vec![PlistValue::Dictionary(entry)])
}

fn build_orion_current_session_sample(seed: u64) -> PlistValue {
    let inner_json = serde_json::json!({
        "sessionId": format!("sess-{seed}"),
        "title": "Workspace Tabs",
        "tabs": [
            {
                "id": seed,
                "title": "Current Tab 🚀",
                "url": format!("https://current.test/{seed}"),
                "pinned": true
            }
        ]
    })
    .to_string();

    let mut win_dict = BTreeMap::new();
    win_dict.insert("window".to_string(), PlistValue::String(inner_json));
    win_dict.insert(
        "windowName".to_string(),
        PlistValue::String("Main".to_string()),
    );

    let mut sess_dict = BTreeMap::new();
    sess_dict.insert("window".to_string(), PlistValue::Dictionary(win_dict));

    let mut root = BTreeMap::new();
    root.insert(format!("s{seed}"), PlistValue::Dictionary(sess_dict));
    PlistValue::Dictionary(root)
}

#[test]
fn seeded_xml_and_bplist_self_roundtrip_128_seeds() {
    let seeds = sim_seeds(128);
    assert!(seeds.len() >= 128);

    for seed in seeds {
        let mut rng = SimRng::new(seed ^ 0x51A7_C0DE);

        let value = match seed % 16 {
            0 => build_ns_keyed_archiver_sample(seed),
            1 => build_orion_synced_snapshot_sample(seed),
            2 => build_orion_current_session_sample(seed),
            _ => gen_plist_value(&mut rng, 0, false),
        };

        let xml_bytes = encode_xml_plist(&value);
        let bin_bytes = encode_bplist00(&value);

        let from_xml = parse_plist(&xml_bytes)
            .unwrap_or_else(|err| panic!("seed={seed}: parse XML failed: {err}"));
        let from_bin = parse_plist(&bin_bytes)
            .unwrap_or_else(|err| panic!("seed={seed}: parse bplist00 failed: {err}"));

        assert_plist_equiv(&from_xml, &value, &format!("seed={seed} xml"));
        assert_plist_equiv(&from_bin, &value, &format!("seed={seed} bin"));
        assert_plist_equiv(&from_bin, &from_xml, &format!("seed={seed} bin-vs-xml"));

        let bin_with_null = gen_plist_value(&mut rng, 0, true);
        let bin_null_bytes = encode_bplist00(&bin_with_null);
        let parsed_null = parse_plist(&bin_null_bytes)
            .unwrap_or_else(|err| panic!("seed={seed}: parse bplist00+null failed: {err}"));
        assert_plist_equiv(&parsed_null, &bin_with_null, &format!("seed={seed} null"));
    }

    let snap = build_orion_synced_snapshot_sample(7);
    let snap_bin = encode_bplist00(&snap);
    let snap_xml = encode_xml_plist(&snap);
    let tabs_bin =
        parse_orion_synced_snapshot(Path::new("snap.plist"), &snap_bin, SyncedSource::Archived)
            .expect("orion snapshot binary");
    let tabs_xml =
        parse_orion_synced_snapshot(Path::new("snap.plist"), &snap_xml, SyncedSource::Archived)
            .expect("orion snapshot xml");
    assert_eq!(tabs_bin, tabs_xml);
    assert_eq!(tabs_bin.len(), 1);
    assert_eq!(
        tabs_bin[0].last_synced.as_deref(),
        Some("2026-01-02T03:04:05Z")
    );
    assert_eq!(
        tabs_bin[0].modified.as_deref(),
        Some("2025-12-31T23:59:59Z")
    );

    let cur = build_orion_current_session_sample(9);
    let cur_bin = encode_bplist00(&cur);
    let cur_xml = encode_xml_plist(&cur);
    let cur_tabs_bin = parse_orion_current_session_state(Path::new("cur.plist"), &cur_bin)
        .expect("orion current binary");
    let cur_tabs_xml = parse_orion_current_session_state(Path::new("cur.plist"), &cur_xml)
        .expect("orion current xml");
    assert_eq!(cur_tabs_bin, cur_tabs_xml);
    assert_eq!(cur_tabs_bin.len(), 1);
    assert_eq!(cur_tabs_bin[0].id, "s9.9");
}

#[cfg(target_os = "macos")]
fn run_plutil(format: &str, input: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("/usr/bin/plutil")
        .args(["-convert", format, "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input)?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "plutil -convert {format} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

#[cfg(target_os = "macos")]
#[test]
fn macos_plutil_differential_128_seeds() {
    let probe = run_plutil(
        "binary1",
        b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><true/></plist>",
    );
    if let Err(error) = probe {
        if std::env::var_os("NIX_BUILD_TOP").is_some()
            && matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            )
        {
            return;
        }
        panic!("expected /usr/bin/plutil to work on macOS: {error}");
    }

    let seeds = sim_seeds(128);
    assert!(seeds.len() >= 128);

    for seed in seeds {
        let mut rng = SimRng::new(seed ^ 0xD1FF_9115);
        let value = match seed % 16 {
            0 => build_ns_keyed_archiver_sample(seed),
            1 => build_orion_synced_snapshot_sample(seed),
            2 => build_orion_current_session_sample(seed),
            _ => gen_plist_value(&mut rng, 0, false),
        };

        let xml_in = encode_xml_plist(&value);
        let plutil_bin = run_plutil("binary1", &xml_in)
            .unwrap_or_else(|err| panic!("seed={seed}: plutil binary1 failed: {err}"));
        let plutil_xml = run_plutil("xml1", &plutil_bin)
            .unwrap_or_else(|err| panic!("seed={seed}: plutil xml1 failed: {err}"));

        let decoded_bin = parse_plist(&plutil_bin)
            .unwrap_or_else(|err| panic!("seed={seed}: parse_plist(plutil binary1) failed: {err}"));
        let decoded_xml = parse_plist(&plutil_xml)
            .unwrap_or_else(|err| panic!("seed={seed}: parse_plist(plutil xml1) failed: {err}"));

        assert_plist_equiv(&decoded_bin, &value, &format!("seed={seed} plutil-bin"));
        assert_plist_equiv(&decoded_xml, &value, &format!("seed={seed} plutil-xml"));
        assert_plist_equiv(
            &decoded_bin,
            &decoded_xml,
            &format!("seed={seed} plutil-bin-vs-xml"),
        );

        let our_bin = encode_bplist00(&value);
        let round_xml = run_plutil("xml1", &our_bin)
            .unwrap_or_else(|err| panic!("seed={seed}: plutil rejected our bplist00: {err}"));
        let decoded_round = parse_plist(&round_xml)
            .unwrap_or_else(|err| panic!("seed={seed}: parse_plist(round xml1) failed: {err}"));
        assert_plist_equiv(
            &decoded_round,
            &value,
            &format!("seed={seed} our-bin-via-plutil"),
        );
    }
}

#[test]
fn xml_and_bplist_special_syntax_and_shared_refs() {
    let xml = b"\xEF\xBB\xBF\
        <?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <!-- leading comment -->\n\
        <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\" [\n\
          <!ENTITY unused \"ok\">\n\
        ]>\n\
        <plist version='1.0'>\n\
          <!-- inside plist -->\n\
          <dict>\n\
            <key>cdata</key><string><![CDATA[x < y & z > w \"q\" 's']]></string>\n\
            <key>entities</key><string>&lt;&gt;&amp;&quot;&apos;&#65;&#x42;&#128640;&#x1F980;</string>\n\
            <key>comment_in_str</key><string>ab<!-- ignored -->cd</string>\n\
            <key>empty_str</key><string/>\n\
            <key>empty_data</key><data/>\n\
            <key>ws_data</key><data> \n\t SGVs\r\nbG8= \n </data>\n\
            <key>empty_arr</key><array/>\n\
            <key>empty_dict</key><dict/>\n\
            <key>hex_int</key><integer>0x1A</integer>\n\
            <key>neg_hex</key><integer>-0x10</integer>\n\
            <key>plus_int</key><integer>+99</integer>\n\
            <key>frac_date</key><date>2026-01-02T03:04:05.500Z</date>\n\
            <key>open_bools</key><array><true></true><false></false></array>\n\
            <key>reals</key><array><real>nan</real><real>inf</real><real>-inf</real></array>\n\
            <key/><string>empty-key-val</string>\n\
          </dict>\n\
        </plist>\n\
        <!-- trailing comment -->\n";

    let parsed = parse_plist(xml).expect("special XML syntax parses");
    let dict = parsed.as_dictionary().expect("root dict");
    assert_eq!(
        dict.get("cdata").and_then(PlistValue::as_string),
        Some("x < y & z > w \"q\" 's'")
    );
    assert_eq!(
        dict.get("entities").and_then(PlistValue::as_string),
        Some("<>&\"'AB🚀🦀")
    );
    assert_eq!(
        dict.get("comment_in_str").and_then(PlistValue::as_string),
        Some("abcd")
    );
    assert_eq!(
        dict.get("empty_str").and_then(PlistValue::as_string),
        Some("")
    );
    assert_eq!(
        dict.get("empty_data").and_then(PlistValue::as_data),
        Some(&[][..])
    );
    assert_eq!(
        dict.get("ws_data").and_then(PlistValue::as_data),
        Some(&b"Hello"[..])
    );
    assert_eq!(
        dict.get("empty_arr").and_then(PlistValue::as_array),
        Some(&[][..])
    );
    assert!(dict
        .get("empty_dict")
        .and_then(PlistValue::as_dictionary)
        .is_some_and(BTreeMap::is_empty));
    assert_eq!(
        dict.get("hex_int").and_then(PlistValue::as_integer),
        Some(26)
    );
    assert_eq!(
        dict.get("neg_hex").and_then(PlistValue::as_integer),
        Some(-16)
    );
    assert_eq!(
        dict.get("plus_int").and_then(PlistValue::as_integer),
        Some(99)
    );
    assert_eq!(
        dict.get("").and_then(PlistValue::as_string),
        Some("empty-key-val")
    );
    let frac_date = dict.get("frac_date").and_then(PlistValue::as_date).unwrap();
    assert!((frac_date.apple_epoch_secs().fract() - 0.5).abs() < 1e-9);
    let reals = dict.get("reals").and_then(PlistValue::as_array).unwrap();
    assert!(reals[0].as_real().unwrap().is_nan());
    assert_eq!(reals[1].as_real().unwrap(), f64::INFINITY);
    assert_eq!(reals[2].as_real().unwrap(), f64::NEG_INFINITY);

    let mut f32_bplist = Vec::new();
    f32_bplist.extend_from_slice(b"bplist00");
    let off0 = f32_bplist.len();
    f32_bplist.push(0xA3);
    f32_bplist.extend_from_slice(&[1, 2, 2]);
    let off1 = f32_bplist.len();
    f32_bplist.push(0x22);
    f32_bplist.extend_from_slice(&1.5f32.to_be_bytes());
    let off2 = f32_bplist.len();
    f32_bplist.push(0x74);
    f32_bplist.extend_from_slice("🚀".as_bytes());
    let table_off = f32_bplist.len();
    f32_bplist.extend_from_slice(&[off0 as u8, off1 as u8, off2 as u8]);
    f32_bplist.extend_from_slice(&[0u8; 6]);
    f32_bplist.push(1);
    f32_bplist.push(1);
    f32_bplist.extend_from_slice(&3u64.to_be_bytes());
    f32_bplist.extend_from_slice(&0u64.to_be_bytes());
    f32_bplist.extend_from_slice(&(table_off as u64).to_be_bytes());

    let shared = parse_plist(&f32_bplist).expect("shared DAG ref + f32 + utf8 bplist");
    assert_eq!(
        shared,
        PlistValue::Array(vec![
            PlistValue::Real(1.5),
            PlistValue::String("🚀".to_string()),
            PlistValue::String("🚀".to_string()),
        ])
    );
}

fn build_nested_arrays_value(depth: usize) -> PlistValue {
    let mut current = PlistValue::Integer(1);
    for _ in 0..depth {
        current = PlistValue::Array(vec![current]);
    }
    current
}

fn build_raw_bplist(objects: &[Vec<u8>], top: u64, offset_int_size: u8, ref_size: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"bplist00");
    let mut offsets = Vec::with_capacity(objects.len());
    for obj in objects {
        offsets.push(out.len());
        out.extend_from_slice(obj);
    }
    let table_off = out.len();
    for off in offsets {
        write_be_int_sized(&mut out, off, offset_int_size);
    }
    out.extend_from_slice(&[0u8; 6]);
    out.push(offset_int_size);
    out.push(ref_size);
    out.extend_from_slice(&(objects.len() as u64).to_be_bytes());
    out.extend_from_slice(&top.to_be_bytes());
    out.extend_from_slice(&(table_off as u64).to_be_bytes());
    out
}

#[test]
fn adversarial_plist_fuzzing_zero_panics() {
    let depth_ok = build_nested_arrays_value(MAX_NESTING_DEPTH);
    assert!(parse_plist(&encode_bplist00(&depth_ok)).is_ok());
    assert!(parse_plist(&encode_xml_plist(&depth_ok)).is_ok());

    let depth_too_deep = build_nested_arrays_value(MAX_NESTING_DEPTH + 1);
    assert_eq!(
        parse_plist(&encode_bplist00(&depth_too_deep)),
        Err(PlistError::NestingDepthExceeded {
            max: MAX_NESTING_DEPTH
        })
    );
    assert_eq!(
        parse_plist(&encode_xml_plist(&depth_too_deep)),
        Err(PlistError::NestingDepthExceeded {
            max: MAX_NESTING_DEPTH
        })
    );

    let self_cycle = build_raw_bplist(&[vec![0xA1, 0x00]], 0, 1, 1);
    assert_eq!(
        parse_plist(&self_cycle),
        Err(PlistError::CyclicReference { index: 0 })
    );

    let mutual_cycle = build_raw_bplist(&[vec![0xA1, 0x01], vec![0xA1, 0x00]], 0, 1, 1);
    assert_eq!(
        parse_plist(&mutual_cycle),
        Err(PlistError::CyclicReference { index: 0 })
    );

    let mut dag_objects = Vec::new();
    for i in 0..25usize {
        let next = (i + 1) as u8;
        dag_objects.push(vec![0xA2, next, next]);
    }
    dag_objects.push(vec![0x09]);
    let dag_bomb = build_raw_bplist(&dag_objects, 0, 1, 1);
    assert!(matches!(
        parse_plist(&dag_bomb),
        Err(PlistError::ObjectCountExceeded { .. })
    ));

    let non_string_key = build_raw_bplist(&[vec![0xD1, 0x01, 0x01], vec![0x10, 0x05]], 0, 1, 1);
    assert_eq!(
        parse_plist(&non_string_key),
        Err(PlistError::InvalidDictionaryKey)
    );

    let lone_high_surrogate = build_raw_bplist(&[vec![0x61, 0xD8, 0x00]], 0, 1, 1);
    assert_eq!(
        parse_plist(&lone_high_surrogate),
        Err(PlistError::InvalidUtf16)
    );

    let lone_low_surrogate = build_raw_bplist(&[vec![0x61, 0xDC, 0x00]], 0, 1, 1);
    assert_eq!(
        parse_plist(&lone_low_surrogate),
        Err(PlistError::InvalidUtf16)
    );

    let reversed_surrogates = build_raw_bplist(&[vec![0x62, 0xDC, 0x00, 0xD8, 0x00]], 0, 1, 1);
    assert_eq!(
        parse_plist(&reversed_surrogates),
        Err(PlistError::InvalidUtf16)
    );

    let non_ascii_in_ascii = build_raw_bplist(&[vec![0x51, 0xFF]], 0, 1, 1);
    assert_eq!(
        parse_plist(&non_ascii_in_ascii),
        Err(PlistError::InvalidUtf8)
    );

    let mut nan_date_obj = vec![0x33];
    nan_date_obj.extend_from_slice(&f64::NAN.to_be_bytes());
    let nan_date = build_raw_bplist(&[nan_date_obj], 0, 1, 1);
    assert!(matches!(
        parse_plist(&nan_date),
        Err(PlistError::InvalidDate(_))
    ));

    let huge_len = build_raw_bplist(
        &[vec![
            0x4F, 0x13, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]],
        0,
        1,
        1,
    );
    assert!(parse_plist(&huge_len).is_err());

    for bad_marker in [0x01u8, 0x0F, 0x15, 0x20, 0x24, 0x30, 0x90, 0xC0, 0xE0, 0xF0] {
        let bad = build_raw_bplist(&[vec![bad_marker, 0, 0, 0, 0]], 0, 1, 1);
        assert!(
            parse_plist(&bad).is_err(),
            "marker 0x{bad_marker:02x} must fail"
        );
    }

    let valid_bin = build_raw_bplist(&[vec![0x09]], 0, 1, 1);
    for trunc in 0..valid_bin.len() {
        assert!(
            parse_plist(&valid_bin[..trunc]).is_err(),
            "truncated bplist len={trunc} must fail"
        );
    }

    let mut bad_offset_size = valid_bin.clone();
    bad_offset_size[valid_bin.len() - 26] = 3;
    assert!(parse_plist(&bad_offset_size).is_err());

    let mut bad_ref_size = valid_bin.clone();
    bad_ref_size[valid_bin.len() - 25] = 0;
    assert!(parse_plist(&bad_ref_size).is_err());

    let mut oob_offset = valid_bin.clone();
    oob_offset[9] = 250;
    assert!(parse_plist(&oob_offset).is_err());

    let mut header_offset = valid_bin.clone();
    header_offset[9] = 4;
    assert!(parse_plist(&header_offset).is_err());

    let invalid_xml_cases: &[&[u8]] = &[
        b"",
        b"not xml at all",
        b"bplist00",
        b"<plist/>",
        b"<plist></plist>",
        b"<plist><true/></plist> trailing",
        b"<plist><true></false></plist>",
        b"<plist><!-- unterminated",
        b"<!DOCTYPE plist [ <unterminated",
        b"<plist><string><![CDATA[unterminated</string></plist>",
        b"<plist><string>a < b</string></plist>",
        b"<plist><string>&unknown;</string></plist>",
        b"<plist><string>&amp</string></plist>",
        b"<plist><string>&#0;</string></plist>",
        b"<plist><string>&#xD800;</string></plist>",
        b"<plist><string>&#x110000;</string></plist>",
        b"<plist><string>&#;</string></plist>",
        b"<plist><string>&#x;</string></plist>",
        b"<plist><integer/></plist>",
        b"<plist><integer>abc</integer></plist>",
        b"<plist><integer>99999999999999999999999999999</integer></plist>",
        b"<plist><integer>-9223372036854775809</integer></plist>",
        b"<plist><real/></plist>",
        b"<plist><real>not-float</real></plist>",
        b"<plist><date/></plist>",
        b"<plist><date>2026-02-29T00:00:00Z</date></plist>",
        b"<plist><date>2026-13-01T00:00:00Z</date></plist>",
        b"<plist><date>2026-01-01T24:00:00Z</date></plist>",
        b"<plist><date>2026-01-01 00:00:00Z</date></plist>",
        b"<plist><data>A</data></plist>",
        b"<plist><data>AB</data></plist>",
        b"<plist><data>===</data></plist>",
        b"<plist><data>SGVsbG8!</data></plist>",
        b"<plist><data>AB==</data></plist>",
        b"<plist><data>SGVsbG8=AAAA</data></plist>",
        b"<plist><dict><key>orphan</key></dict></plist>",
        b"<plist><dict><string>not-a-key</string></dict></plist>",
        b"<plist><unknown/></plist>",
        &[0xFF, 0xFE, 0x00, 0x3C],
    ];
    for (idx, case) in invalid_xml_cases.iter().enumerate() {
        assert!(
            parse_plist(case).is_err(),
            "invalid case #{idx} unexpectedly succeeded"
        );
    }

    let seed_val = build_ns_keyed_archiver_sample(1);
    let base_bin = encode_bplist00(&seed_val);
    let base_xml = encode_xml_plist(&seed_val);

    let mut rng = SimRng::new(0xBAD_F00D_1234_5678);
    for iter in 0..512usize {
        let mut buf = match iter % 3 {
            0 => base_bin.clone(),
            1 => base_xml.clone(),
            _ => {
                let len = rng.gen_range_usize(0, 128);
                (0..len).map(|_| (rng.next_u64() & 0xFF) as u8).collect()
            }
        };

        if !buf.is_empty() {
            let flips = rng.gen_range_usize(1, 6);
            for _ in 0..flips {
                let pos = rng.gen_range_usize(0, buf.len() - 1);
                buf[pos] ^= ((rng.next_u64() & 0xFF) as u8) | 1;
            }
            if rng.gen_bool(1, 3) {
                let cut = rng.gen_range_usize(0, buf.len());
                buf.truncate(cut);
            }
        }

        let _ = parse_plist(&buf);
    }
}
