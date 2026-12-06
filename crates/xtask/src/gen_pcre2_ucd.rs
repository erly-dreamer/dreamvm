//! Generator for Unicode 16.0.0 UCD lookup tables in `erly-pcre2`.
//!
//! Reads official Unicode Character Database 16.0.0 `.txt` files from a local
//! directory and emits compact 2-stage `const`/`static` lookup tables in
//! `crates/erly-pcre2/src/ucd/tables.rs`:
//!
//! ```text
//! cargo xtask gen-pcre2-ucd <ucd-16.0.0-dir>
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::workspace::workspace_root;

const OUTPUT: &str = "crates/erly-pcre2/src/ucd/tables.rs";
const NUM_CODEPOINTS: usize = 0x11_0000;
const BLOCK_SHIFT: usize = 7;
const BLOCK_SIZE: usize = 1 << BLOCK_SHIFT;
const NUM_BLOCKS: usize = NUM_CODEPOINTS / BLOCK_SIZE;

/// General Category codes grouped by major category (C, L, M, N, P, S, Z).
const GC_NAMES: &[&str] = &[
    // C (0..5)
    "Cn", "Cc", "Cf", "Co", "Cs", // L (5..10)
    "Ll", "Lm", "Lo", "Lt", "Lu", // M (10..13)
    "Mc", "Me", "Mn", // N (13..16)
    "Nd", "Nl", "No", // P (16..23)
    "Pc", "Pd", "Pe", "Pf", "Pi", "Po", "Ps", // S (23..27)
    "Sc", "Sk", "Sm", "So", // Z (27..30)
    "Zl", "Zp", "Zs",
];

/// Grapheme_Cluster_Break values.
const GCB_NAMES: &[&str] = &[
    "Other",
    "CR",
    "LF",
    "Control",
    "Extend",
    "ZWJ",
    "Regional_Indicator",
    "Prepend",
    "SpacingMark",
    "L",
    "V",
    "T",
    "LV",
    "LVT",
];

/// Bidi_Class short codes in deterministic order (`L` = 0 as default).
const BC_SHORT_NAMES: &[&str] = &[
    "L", "AL", "AN", "B", "BN", "CS", "EN", "ES", "ET", "FSI", "LRE", "LRI", "LRO", "NSM", "ON",
    "PDF", "PDI", "R", "RLE", "RLI", "RLO", "S", "WS",
];

/// Canonical binary properties packed into `UcdRecord::bprops` (u64 bitmask).
const BPROP_NAMES: &[&str] = &[
    // From PropList.txt (0..30)
    "ASCII_Hex_Digit",
    "Bidi_Control",
    "Dash",
    "Deprecated",
    "Diacritic",
    "Extender",
    "Hex_Digit",
    "Hyphen",
    "ID_Compat_Math_Continue",
    "ID_Compat_Math_Start",
    "Ideographic",
    "IDS_Binary_Operator",
    "IDS_Trinary_Operator",
    "IDS_Unary_Operator",
    "Join_Control",
    "Logical_Order_Exception",
    "Modifier_Combining_Mark",
    "Noncharacter_Code_Point",
    "Pattern_Syntax",
    "Pattern_White_Space",
    "Prepended_Concatenation_Mark",
    "Quotation_Mark",
    "Radical",
    "Regional_Indicator",
    "Sentence_Terminal",
    "Soft_Dotted",
    "Terminal_Punctuation",
    "Unified_Ideograph",
    "Variation_Selector",
    "White_Space",
    // From DerivedCoreProperties.txt (30..49)
    "Alphabetic",
    "Cased",
    "Case_Ignorable",
    "Changes_When_Casefolded",
    "Changes_When_Casemapped",
    "Changes_When_Lowercased",
    "Changes_When_Titlecased",
    "Changes_When_Uppercased",
    "Default_Ignorable_Code_Point",
    "Grapheme_Base",
    "Grapheme_Extend",
    "Grapheme_Link",
    "ID_Continue",
    "ID_Start",
    "Lowercase",
    "Math",
    "Uppercase",
    "XID_Continue",
    "XID_Start",
    // From DerivedBinaryProperties.txt (49..50)
    "Bidi_Mirrored",
    // From emoji-data.txt (50..56)
    "Emoji",
    "Emoji_Component",
    "Emoji_Modifier",
    "Emoji_Modifier_Base",
    "Emoji_Presentation",
    "Extended_Pictographic",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RawRecord {
    gc: u8,
    script: u8,
    scx_idx: u16,
    gcb_incb: u8,
    bidi_class: u8,
    bprops: u64,
}

type AliasTable = (HashMap<String, u8>, Vec<(String, u8)>);
type CaseFoldTables = (Vec<u32>, Vec<(u32, u16)>);

pub(crate) fn gen_pcre2_ucd(args: &[String]) -> Result<(), String> {
    let [ucd_dir] = args else {
        return Err("usage: cargo xtask gen-pcre2-ucd <ucd-16.0.0-dir>".to_owned());
    };
    let dir = Path::new(ucd_dir);
    let root = workspace_root()?;

    let unicode_data = read_ucd(dir, "UnicodeData.txt")?;
    let case_folding = read_ucd(dir, "CaseFolding.txt")?;
    let scripts_txt = read_ucd(dir, "Scripts.txt")?;
    let scx_txt = read_ucd(dir, "ScriptExtensions.txt")?;
    let prop_list = read_ucd(dir, "PropList.txt")?;
    let derived_core = read_ucd(dir, "DerivedCoreProperties.txt")?;
    let derived_binary = read_ucd(dir, "extracted/DerivedBinaryProperties.txt")?;
    let gcb_txt = read_ucd(dir, "auxiliary/GraphemeBreakProperty.txt")?;
    let emoji_txt = read_ucd(dir, "emoji/emoji-data.txt")?;
    let bidi_txt = read_ucd(dir, "extracted/DerivedBidiClass.txt")?;
    let prop_aliases = read_ucd(dir, "PropertyAliases.txt")?;
    let prop_val_aliases = read_ucd(dir, "PropertyValueAliases.txt")?;

    // 1. Parse PropertyValueAliases.txt for Scripts (`sc`) and Bidi_Class (`bc`).
    let (script_by_name, script_aliases) = parse_script_aliases(&prop_val_aliases)?;
    let (bc_by_name, bc_aliases) = parse_bidi_aliases(&prop_val_aliases)?;

    // 2. Parse PropertyAliases.txt for binary property aliases.
    let bprop_index: HashMap<&str, usize> = BPROP_NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i))
        .collect();
    let bprop_aliases = parse_bprop_aliases(&prop_aliases, &bprop_index);

    // 3. Allocate per-codepoint property arrays.
    let mut gc_arr = vec![0u8; NUM_CODEPOINTS]; // default Cn = 0
    let unknown_script = *script_by_name
        .get(&normalize_name("Unknown"))
        .ok_or("missing Unknown script in PropertyValueAliases.txt")?;
    let mut script_arr = vec![unknown_script; NUM_CODEPOINTS];
    let mut scx_arr: Vec<Vec<u8>> = vec![Vec::new(); NUM_CODEPOINTS];
    let mut gcb_arr = vec![0u8; NUM_CODEPOINTS]; // default Other = 0
    let mut incb_arr = vec![0u8; NUM_CODEPOINTS]; // default None = 0
    let mut bc_arr = vec![0u8; NUM_CODEPOINTS]; // default L = 0
    let mut bprops_arr = vec![0u64; NUM_CODEPOINTS];

    // 4. General Category from UnicodeData.txt
    parse_unicode_data_gc(&unicode_data, &mut gc_arr)?;

    // 5. Scripts from Scripts.txt
    parse_range_table(&scripts_txt, |start, end, val| {
        let norm = normalize_name(val);
        let id = *script_by_name
            .get(&norm)
            .ok_or_else(|| format!("unknown script `{val}` in Scripts.txt"))?;
        for slot in &mut script_arr[start..=end] {
            *slot = id;
        }
        Ok(())
    })?;

    // 6. Script Extensions from ScriptExtensions.txt
    parse_range_table(&scx_txt, |start, end, val| {
        let mut ids = Vec::new();
        for tok in val.split_whitespace() {
            let norm = normalize_name(tok);
            let id = *script_by_name
                .get(&norm)
                .ok_or_else(|| format!("unknown script `{tok}` in ScriptExtensions.txt"))?;
            ids.push(id);
        }
        ids.sort_unstable();
        ids.dedup();
        for slot in &mut scx_arr[start..=end] {
            slot.clone_from(&ids);
        }
        Ok(())
    })?;

    // 7. Grapheme_Cluster_Break from auxiliary/GraphemeBreakProperty.txt
    let gcb_map: HashMap<&str, u8> = GCB_NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i as u8))
        .collect();
    parse_range_table(&gcb_txt, |start, end, val| {
        let id = *gcb_map
            .get(val)
            .ok_or_else(|| format!("unknown GCB `{val}`"))?;
        for slot in &mut gcb_arr[start..=end] {
            *slot = id;
        }
        Ok(())
    })?;

    // 8. Bidi_Class from extracted/DerivedBidiClass.txt (honoring @missing defaults first)
    parse_bidi_class(&bidi_txt, &bc_by_name, &mut bc_arr)?;

    // 9. Binary properties from PropList, DerivedCoreProperties, DerivedBinaryProperties, emoji-data
    for txt in [&prop_list, &derived_binary, &emoji_txt] {
        parse_range_table(txt, |start, end, val| {
            if let Some(&bit) = bprop_index.get(val) {
                let mask = 1u64 << bit;
                for slot in &mut bprops_arr[start..=end] {
                    *slot |= mask;
                }
            }
            Ok(())
        })?;
    }

    // DerivedCoreProperties also carries `InCB; Consonant|Extend|Linker|None`.
    for raw_line in derived_core.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(';').map(str::trim).collect();
        if parts.len() < 2 {
            continue;
        }
        let (start, end) = parse_cp_range(parts[0])?;
        if parts[1] == "InCB" {
            let val = parts.get(2).copied().unwrap_or("");
            let code = match val {
                "None" => 0u8,
                "Consonant" => 1u8,
                "Extend" => 2u8,
                "Linker" => 3u8,
                other => return Err(format!("unknown InCB value `{other}`")),
            };
            for slot in &mut incb_arr[start..=end] {
                *slot = code;
            }
        } else if let Some(&bit) = bprop_index.get(parts[1]) {
            let mask = 1u64 << bit;
            for slot in &mut bprops_arr[start..=end] {
                *slot |= mask;
            }
        }
    }

    // 10. Deduplicate Script Extensions lists (`SCX_LISTS`).
    let mut scx_lists: Vec<u8> = vec![0]; // index 0 = empty (fall back to script)
    let mut scx_dedup: HashMap<Vec<u8>, u16> = HashMap::new();
    let mut scx_indices = vec![0u16; NUM_CODEPOINTS];
    for (cp, list) in scx_arr.iter().enumerate() {
        if list.is_empty() {
            continue;
        }
        let idx = if let Some(&existing) = scx_dedup.get(list) {
            existing
        } else {
            let pos =
                u16::try_from(scx_lists.len()).map_err(|_| "SCX_LISTS exceeded u16".to_owned())?;
            scx_lists.push(u8::try_from(list.len()).map_err(|_| "SCX list too long".to_owned())?);
            scx_lists.extend_from_slice(list);
            scx_dedup.insert(list.clone(), pos);
            pos
        };
        scx_indices[cp] = idx;
    }

    // 11. Build deduplicated UcdRecords and 2-stage tables (block size 128).
    let mut records: Vec<RawRecord> = Vec::new();
    let mut rec_dedup: HashMap<RawRecord, u16> = HashMap::new();
    let mut cp_rec_idx = vec![0u16; NUM_CODEPOINTS];

    for cp in 0..NUM_CODEPOINTS {
        let rec = RawRecord {
            gc: gc_arr[cp],
            script: script_arr[cp],
            scx_idx: scx_indices[cp],
            gcb_incb: (gcb_arr[cp] & 0x1F) | ((incb_arr[cp] & 0x03) << 5),
            bidi_class: bc_arr[cp],
            bprops: bprops_arr[cp],
        };
        let idx = if let Some(&existing) = rec_dedup.get(&rec) {
            existing
        } else {
            let pos = u16::try_from(records.len())
                .map_err(|_| "unique UcdRecords exceeded u16".to_owned())?;
            records.push(rec);
            rec_dedup.insert(rec, pos);
            pos
        };
        cp_rec_idx[cp] = idx;
    }

    let mut stage1 = vec![0u16; NUM_BLOCKS];
    let mut stage2: Vec<u16> = Vec::new();
    let mut block_dedup: HashMap<Vec<u16>, u16> = HashMap::new();

    for (blk, slot) in stage1.iter_mut().enumerate() {
        let slice = &cp_rec_idx[blk * BLOCK_SIZE..(blk + 1) * BLOCK_SIZE];
        let blk_id = if let Some(&existing) = block_dedup.get(slice) {
            existing
        } else {
            let id = u16::try_from(stage2.len() / BLOCK_SIZE)
                .map_err(|_| "STAGE2 block count exceeded u16".to_owned())?;
            stage2.extend_from_slice(slice);
            block_dedup.insert(slice.to_vec(), id);
            id
        };
        *slot = blk_id;
    }

    // 12. Parse CaseFolding.txt (C and S entries) into equivalence sets.
    let (case_fold_sets, case_fold_index) = build_case_folding(&case_folding)?;

    // 13. Render Rust source.
    let rendered = render_tables(
        &records,
        &stage1,
        &stage2,
        &scx_lists,
        &script_aliases,
        &bc_aliases,
        &bprop_aliases,
        &case_fold_sets,
        &case_fold_index,
    );

    let out_path = root.join(OUTPUT);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    fs::write(&out_path, rendered).map_err(|e| format!("writing {}: {e}", out_path.display()))?;
    eprintln!(
        "gen-pcre2-ucd: wrote {OUTPUT} ({} unique records, {} stage2 blocks, {} scx bytes, {} case-fold entries)",
        records.len(),
        stage2.len() / BLOCK_SIZE,
        scx_lists.len(),
        case_fold_index.len(),
    );
    Ok(())
}

fn read_ucd(dir: &Path, rel: &str) -> Result<String, String> {
    let path = dir.join(rel);
    fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn normalize_name(s: &str) -> String {
    s.bytes()
        .filter(|b| b.is_ascii_alphanumeric())
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn parse_cp_range(field: &str) -> Result<(usize, usize), String> {
    if let Some((a, b)) = field.split_once("..") {
        let start =
            usize::from_str_radix(a.trim(), 16).map_err(|e| format!("bad cp `{a}`: {e}"))?;
        let end = usize::from_str_radix(b.trim(), 16).map_err(|e| format!("bad cp `{b}`: {e}"))?;
        Ok((start, end))
    } else {
        let cp = usize::from_str_radix(field.trim(), 16)
            .map_err(|e| format!("bad cp `{field}`: {e}"))?;
        Ok((cp, cp))
    }
}

fn parse_range_table(
    text: &str,
    mut on_entry: impl FnMut(usize, usize, &str) -> Result<(), String>,
) -> Result<(), String> {
    for raw_line in text.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((range_str, rest)) = line.split_once(';') else {
            continue;
        };
        let val = rest.split(';').next().unwrap_or("").trim();
        let (start, end) = parse_cp_range(range_str)?;
        on_entry(start, end, val)?;
    }
    Ok(())
}

fn parse_unicode_data_gc(text: &str, gc_arr: &mut [u8]) -> Result<(), String> {
    let gc_map: HashMap<&str, u8> = GC_NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i as u8))
        .collect();
    let mut range_start: Option<(usize, u8)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(';').collect();
        if fields.len() < 3 {
            continue;
        }
        let cp = usize::from_str_radix(fields[0].trim(), 16)
            .map_err(|e| format!("bad UnicodeData cp `{}`: {e}", fields[0]))?;
        let name = fields[1].trim();
        let gc = *gc_map
            .get(fields[2].trim())
            .ok_or_else(|| format!("unknown GC `{}`", fields[2]))?;

        if name.ends_with(", First>") {
            range_start = Some((cp, gc));
        } else if name.ends_with(", Last>") {
            let (start, start_gc) = range_start.take().ok_or("unmatched Last> in UnicodeData")?;
            for slot in &mut gc_arr[start..=cp] {
                *slot = start_gc;
            }
        } else {
            gc_arr[cp] = gc;
        }
    }
    Ok(())
}

fn parse_script_aliases(pva: &str) -> Result<AliasTable, String> {
    let mut canonical: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw_line in pva.lines() {
        let line = strip_comment(raw_line).trim();
        if !line.starts_with("sc ") && !line.starts_with("sc;") {
            continue;
        }
        let fields: Vec<&str> = line.split(';').map(str::trim).collect();
        if fields.len() < 3 || fields[0] != "sc" {
            continue;
        }
        let short = fields[1];
        let long = fields[2];
        let entry = canonical.entry(long.to_owned()).or_default();
        entry.push(short.to_owned());
        entry.push(long.to_owned());
        for extra in &fields[3..] {
            if !extra.is_empty() {
                entry.push((*extra).to_owned());
            }
        }
    }

    // Assign deterministic u8 IDs: Unknown = 0, Common = 1, Inherited = 2, then alphabetical.
    let mut ordered = Vec::new();
    for special in ["Unknown", "Common", "Inherited"] {
        if canonical.contains_key(special) {
            ordered.push(special.to_owned());
        }
    }
    for name in canonical.keys() {
        if !matches!(name.as_str(), "Unknown" | "Common" | "Inherited") {
            ordered.push(name.clone());
        }
    }

    let mut by_norm: HashMap<String, u8> = HashMap::new();
    let mut aliases: BTreeMap<String, u8> = BTreeMap::new();
    for (idx, long_name) in ordered.iter().enumerate() {
        let id = u8::try_from(idx).map_err(|_| "too many scripts for u8".to_owned())?;
        for alias in &canonical[long_name] {
            let norm = normalize_name(alias);
            by_norm.insert(norm.clone(), id);
            aliases.insert(norm, id);
        }
    }
    Ok((by_norm, aliases.into_iter().collect()))
}

fn parse_bidi_aliases(pva: &str) -> Result<AliasTable, String> {
    let short_to_id: HashMap<&str, u8> = BC_SHORT_NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i as u8))
        .collect();
    let mut by_norm: HashMap<String, u8> = HashMap::new();
    let mut aliases: BTreeMap<String, u8> = BTreeMap::new();
    for raw_line in pva.lines() {
        let line = strip_comment(raw_line).trim();
        if !line.starts_with("bc ") && !line.starts_with("bc;") {
            continue;
        }
        let fields: Vec<&str> = line.split(';').map(str::trim).collect();
        if fields.len() < 3 || fields[0] != "bc" {
            continue;
        }
        let id = *short_to_id
            .get(fields[1])
            .ok_or_else(|| format!("unknown Bidi_Class short `{}`", fields[1]))?;
        for alias in &fields[1..] {
            if !alias.is_empty() {
                let norm = normalize_name(alias);
                by_norm.insert(norm.clone(), id);
                aliases.insert(norm, id);
            }
        }
    }
    Ok((by_norm, aliases.into_iter().collect()))
}

fn parse_bidi_class(
    text: &str,
    bc_by_name: &HashMap<String, u8>,
    bc_arr: &mut [u8],
) -> Result<(), String> {
    // Pass 1: apply `# @missing: <range>; <value>` defaults in file order.
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("# @missing:") {
            let Some((range_str, val_str)) = rest.split_once(';') else {
                continue;
            };
            let (start, end) = parse_cp_range(range_str)?;
            let norm = normalize_name(val_str.trim());
            let id = *bc_by_name
                .get(&norm)
                .ok_or_else(|| format!("unknown @missing Bidi_Class `{}`", val_str.trim()))?;
            for slot in &mut bc_arr[start..=end] {
                *slot = id;
            }
        }
    }
    // Pass 2: apply explicit entries.
    parse_range_table(text, |start, end, val| {
        let norm = normalize_name(val);
        let id = *bc_by_name
            .get(&norm)
            .ok_or_else(|| format!("unknown Bidi_Class `{val}`"))?;
        for slot in &mut bc_arr[start..=end] {
            *slot = id;
        }
        Ok(())
    })
}

fn parse_bprop_aliases(pa: &str, bprop_index: &HashMap<&str, usize>) -> Vec<(String, u64)> {
    let mut aliases: BTreeMap<String, u64> = BTreeMap::new();
    for (&name, &bit) in bprop_index {
        aliases.insert(normalize_name(name), 1u64 << bit);
    }
    for raw_line in pa.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(';').map(str::trim).collect();
        if fields.len() < 2 {
            continue;
        }
        // Check if any field matches a known canonical binary property name.
        if let Some(&bit) = fields.iter().find_map(|f| bprop_index.get(*f)) {
            let mask = 1u64 << bit;
            for f in &fields {
                if !f.is_empty() {
                    aliases.insert(normalize_name(f), mask);
                }
            }
        }
    }
    aliases.into_iter().collect()
}

fn build_case_folding(text: &str) -> Result<CaseFoldTables, String> {
    // Union-Find over code points that participate in C or S case folding.
    let mut parent: HashMap<u32, u32> = HashMap::new();
    fn find(parent: &mut HashMap<u32, u32>, mut x: u32) -> u32 {
        let mut root = x;
        while let Some(&p) = parent.get(&root) {
            if p == root {
                break;
            }
            root = p;
        }
        while let Some(&p) = parent.get(&x) {
            if p == root {
                break;
            }
            parent.insert(x, root);
            x = p;
        }
        root
    }
    fn union(parent: &mut HashMap<u32, u32>, a: u32, b: u32) {
        parent.entry(a).or_insert(a);
        parent.entry(b).or_insert(b);
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            if ra < rb {
                parent.insert(rb, ra);
            } else {
                parent.insert(ra, rb);
            }
        }
    }

    for raw_line in text.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(';').map(str::trim).collect();
        if fields.len() < 3 {
            continue;
        }
        let status = fields[1];
        if status != "C" && status != "S" {
            continue;
        }
        let from = u32::from_str_radix(fields[0], 16)
            .map_err(|e| format!("bad CaseFolding source `{}`: {e}", fields[0]))?;
        let to = u32::from_str_radix(fields[2], 16)
            .map_err(|e| format!("bad CaseFolding target `{}`: {e}", fields[2]))?;
        union(&mut parent, from, to);
    }

    let keys: Vec<u32> = parent.keys().copied().collect();
    let mut groups: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for cp in keys {
        let root = find(&mut parent, cp);
        groups.entry(root).or_default().insert(cp);
    }

    let mut sets: Vec<u32> = Vec::new();
    let mut index: BTreeMap<u32, u16> = BTreeMap::new();
    for members in groups.values() {
        if members.len() < 2 {
            continue;
        }
        let offset =
            u16::try_from(sets.len()).map_err(|_| "CASE_FOLD_SETS exceeded u16".to_owned())?;
        sets.push(members.len() as u32);
        for &cp in members {
            sets.push(cp);
            index.insert(cp, offset);
        }
    }
    Ok((sets, index.into_iter().collect()))
}

#[allow(clippy::too_many_arguments)]
fn render_tables(
    records: &[RawRecord],
    stage1: &[u16],
    stage2: &[u16],
    scx_lists: &[u8],
    script_aliases: &[(String, u8)],
    bc_aliases: &[(String, u8)],
    bprop_aliases: &[(String, u64)],
    case_fold_sets: &[u32],
    case_fold_index: &[(u32, u16)],
) -> String {
    let mut out = String::with_capacity(512 * 1024);
    out.push_str(
        "//! GENERATED by `cargo xtask gen-pcre2-ucd` from Unicode 16.0.0 UCD.\n\
         //! Do not edit by hand.\n\n\
         #![allow(dead_code)]\n\n\
         pub(crate) const UNICODE_VERSION: &str = \"16.0.0\";\n\
         pub(crate) const BLOCK_SHIFT: usize = 7;\n\
         pub(crate) const BLOCK_SIZE: usize = 128;\n\n",
    );

    // General Category constants.
    for (i, &name) in GC_NAMES.iter().enumerate() {
        let _ = writeln!(
            out,
            "pub(crate) const GC_{}: u8 = {i};",
            name.to_ascii_uppercase()
        );
    }
    out.push('\n');

    // GCB constants.
    for (i, &name) in GCB_NAMES.iter().enumerate() {
        let _ = writeln!(
            out,
            "pub(crate) const GCB_{}: u8 = {i};",
            name.to_ascii_uppercase()
        );
    }
    out.push_str(
        "\npub(crate) const INCB_NONE: u8 = 0;\n\
         pub(crate) const INCB_CONSONANT: u8 = 1;\n\
         pub(crate) const INCB_EXTEND: u8 = 2;\n\
         pub(crate) const INCB_LINKER: u8 = 3;\n\n",
    );

    // Bidi_Class constants.
    for (i, &name) in BC_SHORT_NAMES.iter().enumerate() {
        let _ = writeln!(out, "pub(crate) const BC_{name}: u8 = {i};");
    }
    out.push('\n');

    // Binary property bit constants.
    for (i, &name) in BPROP_NAMES.iter().enumerate() {
        let _ = writeln!(
            out,
            "pub(crate) const BPROP_{}: u64 = 1u64 << {i};",
            name.to_ascii_uppercase()
        );
    }
    out.push('\n');

    // UcdRecord struct.
    out.push_str(
        "#[derive(Clone, Copy, Debug)]\n\
         pub(crate) struct UcdRecord {\n\
         \x20   pub gc: u8,\n\
         \x20   pub script: u8,\n\
         \x20   pub scx_idx: u16,\n\
         \x20   pub gcb_incb: u8,\n\
         \x20   pub bidi_class: u8,\n\
         \x20   pub bprops: u64,\n\
         }\n\n\
         impl UcdRecord {\n\
         \x20   #[inline]\n\
         \x20   pub(crate) const fn gcb(self) -> u8 {\n\
         \x20       self.gcb_incb & 0x1F\n\
         \x20   }\n\n\
         \x20   #[inline]\n\
         \x20   pub(crate) const fn incb(self) -> u8 {\n\
         \x20       (self.gcb_incb >> 5) & 0x03\n\
         \x20   }\n\
         }\n\n",
    );

    // RECORDS
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static RECORDS: [UcdRecord; {}] = [",
        records.len()
    );
    for r in records {
        let _ = writeln!(
            out,
            "    UcdRecord {{ gc: {}, script: {}, scx_idx: {}, gcb_incb: {}, bidi_class: {}, bprops: 0x{:016X} }},",
            r.gc, r.script, r.scx_idx, r.gcb_incb, r.bidi_class, r.bprops
        );
    }
    out.push_str("];\n\n");

    // STAGE1
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static STAGE1: [u16; {}] = [",
        stage1.len()
    );
    for chunk in stage1.chunks(16) {
        out.push_str("    ");
        for (i, v) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{v},");
        }
        out.push('\n');
    }
    out.push_str("];\n\n");

    // STAGE2
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static STAGE2: [u16; {}] = [",
        stage2.len()
    );
    for chunk in stage2.chunks(16) {
        out.push_str("    ");
        for (i, v) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{v},");
        }
        out.push('\n');
    }
    out.push_str("];\n\n");

    // SCX_LISTS
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static SCX_LISTS: [u8; {}] = [",
        scx_lists.len()
    );
    for chunk in scx_lists.chunks(16) {
        out.push_str("    ");
        for (i, v) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{v},");
        }
        out.push('\n');
    }
    out.push_str("];\n\n");

    // SCRIPT_ALIASES
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static SCRIPT_ALIASES: &[(&str, u8)] = &["
    );
    for (name, id) in script_aliases {
        let _ = writeln!(out, "    (\"{name}\", {id}),");
    }
    out.push_str("];\n\n");

    // BIDI_CLASS_ALIASES
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static BIDI_CLASS_ALIASES: &[(&str, u8)] = &["
    );
    for (name, id) in bc_aliases {
        let _ = writeln!(out, "    (\"{name}\", {id}),");
    }
    out.push_str("];\n\n");

    // BPROP_ALIASES
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static BPROP_ALIASES: &[(&str, u64)] = &["
    );
    for (name, mask) in bprop_aliases {
        let _ = writeln!(out, "    (\"{name}\", 0x{mask:016X}),");
    }
    out.push_str("];\n\n");

    // CASE_FOLD_SETS
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static CASE_FOLD_SETS: [u32; {}] = [",
        case_fold_sets.len()
    );
    for chunk in case_fold_sets.chunks(12) {
        out.push_str("    ");
        for (i, v) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "0x{v:X},");
        }
        out.push('\n');
    }
    out.push_str("];\n\n");

    // CASE_FOLD_INDEX
    let _ = writeln!(
        out,
        "#[rustfmt::skip]\npub(crate) static CASE_FOLD_INDEX: [(u32, u16); {}] = [",
        case_fold_index.len()
    );
    for chunk in case_fold_index.chunks(6) {
        out.push_str("    ");
        for (i, (cp, off)) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "(0x{cp:X}, {off}),");
        }
        out.push('\n');
    }
    out.push_str("];\n");

    out
}
