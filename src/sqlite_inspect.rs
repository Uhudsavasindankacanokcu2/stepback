use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteSummary {
    pub page_size: u32,
    pub page_count: u32,
    pub change_counter: u32,
    pub schema_cookie: u32,
    pub journal_mode: String,
    pub tables: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteTableDelta {
    pub table: String,
    pub before: Option<u64>,
    pub after: Option<u64>,
    pub destructive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteDelta {
    pub path: String,
    pub change_counter_before: u32,
    pub change_counter_after: u32,
    pub table_deltas: Vec<SqliteTableDelta>,
}

/// Returns true if the file begins with the 16-byte SQLite3 magic header.
pub fn is_sqlite_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    matches!(f.read_exact(&mut header), Ok(())) && &header == SQLITE_MAGIC
}

/// Inspect a SQLite3 database file purely in Rust (no libsqlite3 linkage).
/// Parses header fields, overlays committed uncheckpointed `-wal` frames if present,
/// reads `sqlite_master` from page 1, and counts rows in each table's B-tree.
pub fn inspect_sqlite(path: &Path) -> Option<SqliteSummary> {
    let mut bytes = fs::read(path).ok()?;
    let mut wal_path = path.as_os_str().to_os_string();
    wal_path.push("-wal");
    let wal_file = std::path::PathBuf::from(wal_path);
    if wal_file.exists() {
        if let Ok(wal_bytes) = fs::read(&wal_file) {
            if let Some(overlaid) = apply_wal_overlay(&bytes, &wal_bytes) {
                bytes = overlaid;
            }
        }
    }
    inspect_sqlite_bytes(&bytes)
}

/// Overlay committed SQLite WAL frames (magic 0x377f0682 / 0x377f0683) onto base DB pages in memory.
pub fn apply_wal_overlay(base_db: &[u8], wal: &[u8]) -> Option<Vec<u8>> {
    if base_db.len() < 100 || &base_db[..16] != SQLITE_MAGIC || wal.len() < 32 {
        return None;
    }
    let magic = u32::from_be_bytes([wal[0], wal[1], wal[2], wal[3]]);
    if magic != 0x377f_0682 && magic != 0x377f_0683 {
        return None;
    }
    let raw_ps = u16::from_be_bytes([base_db[16], base_db[17]]);
    let db_page_size: usize = if raw_ps == 1 { 65536 } else { raw_ps as usize };
    let wal_page_size = u32::from_be_bytes([wal[8], wal[9], wal[10], wal[11]]) as usize;
    if wal_page_size != db_page_size || db_page_size < 512 {
        return None;
    }
    let hdr_salt = &wal[16..24];
    let frame_size = 24 + db_page_size;

    let mut committed: BTreeMap<u32, &[u8]> = BTreeMap::new();
    let mut pending: Vec<(u32, &[u8])> = Vec::new();
    let mut max_db_pages = (base_db.len() / db_page_size) as u32;

    let mut pos = 32usize;
    while pos + frame_size <= wal.len() {
        let fh = &wal[pos..pos + 24];
        let page_no = u32::from_be_bytes([fh[0], fh[1], fh[2], fh[3]]);
        let db_size_after = u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]);
        let frame_salt = &fh[8..16];
        if page_no == 0 || frame_salt != hdr_salt {
            break;
        }
        let page_data = &wal[pos + 24..pos + frame_size];
        pending.push((page_no, page_data));
        if db_size_after > 0 {
            for (pno, pdata) in pending.drain(..) {
                committed.insert(pno, pdata);
            }
            max_db_pages = db_size_after;
        }
        pos += frame_size;
    }

    if committed.is_empty() {
        return None;
    }
    let target_len = (max_db_pages as usize).saturating_mul(db_page_size);
    let mut out = base_db.to_vec();
    if out.len() < target_len {
        out.resize(target_len, 0);
    } else if target_len > 0 && out.len() > target_len {
        out.truncate(target_len);
    }
    for (pno, pdata) in committed {
        let start = (pno as usize).saturating_sub(1) * db_page_size;
        if start + db_page_size <= out.len() {
            out[start..start + db_page_size].copy_from_slice(pdata);
        }
    }
    // Reflect live WAL journal mode in header
    if out.len() >= 20 {
        out[18] = 2;
        out[19] = 2;
    }
    Some(out)
}

pub fn inspect_sqlite_bytes(bytes: &[u8]) -> Option<SqliteSummary> {
    if bytes.len() < 100 || &bytes[..16] != SQLITE_MAGIC {
        return None;
    }
    let raw_ps = u16::from_be_bytes([bytes[16], bytes[17]]);
    let page_size: usize = if raw_ps == 1 { 65536 } else { raw_ps as usize };
    if page_size < 512 || !page_size.is_power_of_two() || bytes.len() < page_size {
        return None;
    }

    let write_ver = bytes[18];
    let read_ver = bytes[19];
    let journal_mode = if write_ver == 2 || read_ver == 2 {
        "wal".to_string()
    } else {
        "rollback".to_string()
    };

    let change_counter = u32::from_be_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    let header_page_count = u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
    let actual_pages = (bytes.len() / page_size) as u32;
    let page_count = if header_page_count > 0 {
        header_page_count.min(actual_pages)
    } else {
        actual_pages
    };
    let schema_cookie = u32::from_be_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]);

    let mut tables = BTreeMap::new();
    let schema_entries = read_schema_tables(bytes, page_size, 1);
    for (name, root_page) in schema_entries {
        if name.starts_with("sqlite_") {
            continue;
        }
        let rows = count_table_rows(bytes, page_size, root_page, 0);
        tables.insert(name, rows);
    }

    Some(SqliteSummary {
        page_size: page_size as u32,
        page_count,
        change_counter,
        schema_cookie,
        journal_mode,
        tables,
    })
}

pub fn diff_sqlite(
    path: &str,
    before: &SqliteSummary,
    after: &SqliteSummary,
) -> Option<SqliteDelta> {
    let mut table_deltas = Vec::new();
    let mut all_names = BTreeMap::new();
    for k in before.tables.keys() {
        all_names.insert(k.clone(), ());
    }
    for k in after.tables.keys() {
        all_names.insert(k.clone(), ());
    }
    for name in all_names.keys() {
        let b = before.tables.get(name).copied();
        let a = after.tables.get(name).copied();
        if b != a {
            let destructive = match (b, a) {
                (Some(_), None) => true,
                (Some(bv), Some(av)) => av < bv,
                _ => false,
            };
            table_deltas.push(SqliteTableDelta {
                table: name.clone(),
                before: b,
                after: a,
                destructive,
            });
        }
    }
    if table_deltas.is_empty() && before.change_counter == after.change_counter {
        return None;
    }
    Some(SqliteDelta {
        path: path.to_string(),
        change_counter_before: before.change_counter,
        change_counter_after: after.change_counter,
        table_deltas,
    })
}

fn page_slice(bytes: &[u8], page_size: usize, page_no: u32) -> Option<&[u8]> {
    if page_no == 0 {
        return None;
    }
    let start = (page_no as usize).checked_sub(1)?.checked_mul(page_size)?;
    let end = start.checked_add(page_size)?;
    bytes.get(start..end)
}

fn read_varint(buf: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut val: u64 = 0;
    for i in 0..9 {
        let b = *buf.get(pos + i)?;
        if i == 8 {
            val = (val << 8) | (b as u64);
            return Some((val, i + 1));
        }
        val = (val << 7) | ((b & 0x7f) as u64);
        if (b & 0x80) == 0 {
            return Some((val, i + 1));
        }
    }
    None
}

fn serial_type_len(st: u64) -> Option<usize> {
    match st {
        0 => Some(0),
        1 => Some(1),
        2 => Some(2),
        3 => Some(3),
        4 => Some(4),
        5 => Some(6),
        6 | 7 => Some(8),
        8 | 9 => Some(0),
        10 | 11 => None,
        n if n >= 12 && n.is_multiple_of(2) => Some(((n - 12) / 2) as usize),
        n if n >= 13 => Some(((n - 13) / 2) as usize),
        _ => None,
    }
}

fn read_signed_be(buf: &[u8]) -> i64 {
    if buf.is_empty() {
        return 0;
    }
    let neg = (buf[0] & 0x80) != 0;
    let mut v: i64 = if neg { -1 } else { 0 };
    for &b in buf {
        v = (v << 8) | (b as i64);
    }
    v
}

#[derive(Debug)]
enum ColVal {
    Text(String),
    Int(i64),
    Other,
}

fn parse_record_columns(payload: &[u8]) -> Option<Vec<ColVal>> {
    let (hdr_len, used) = read_varint(payload, 0)?;
    let hdr_len = hdr_len as usize;
    if hdr_len > payload.len() || hdr_len < used {
        return None;
    }
    let mut serials = Vec::new();
    let mut hp = used;
    while hp < hdr_len {
        let (st, n) = read_varint(payload, hp)?;
        hp += n;
        serials.push(st);
    }
    let mut bp = hdr_len;
    let mut cols = Vec::with_capacity(serials.len());
    for st in serials {
        let len = serial_type_len(st)?;
        let slice = payload.get(bp..bp + len)?;
        bp += len;
        let val = match st {
            1..=6 => ColVal::Int(read_signed_be(slice)),
            8 => ColVal::Int(0),
            9 => ColVal::Int(1),
            n if n >= 13 && !n.is_multiple_of(2) => {
                ColVal::Text(String::from_utf8_lossy(slice).into_owned())
            }
            _ => ColVal::Other,
        };
        cols.push(val);
    }
    Some(cols)
}

fn read_schema_tables(bytes: &[u8], page_size: usize, page_no: u32) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    collect_schema_tables(bytes, page_size, page_no, 0, &mut out);
    out
}

fn collect_schema_tables(
    bytes: &[u8],
    page_size: usize,
    page_no: u32,
    depth: u32,
    out: &mut Vec<(String, u32)>,
) {
    if depth > 16 {
        return;
    }
    let Some(page) = page_slice(bytes, page_size, page_no) else {
        return;
    };
    let hdr_off = if page_no == 1 { 100 } else { 0 };
    if page.len() < hdr_off + 8 {
        return;
    }
    let page_type = page[hdr_off];
    let cell_count = u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]) as usize;
    match page_type {
        0x0d => {
            // Table B-tree leaf page
            let ptr_start = hdr_off + 8;
            for i in 0..cell_count {
                let p = ptr_start + i * 2;
                if p + 2 > page.len() {
                    break;
                }
                let cell_off = u16::from_be_bytes([page[p], page[p + 1]]) as usize;
                if cell_off >= page.len() {
                    continue;
                }
                let Some((payload_len, n1)) = read_varint(page, cell_off) else {
                    continue;
                };
                let Some((_rowid, n2)) = read_varint(page, cell_off + n1) else {
                    continue;
                };
                let rec_start = cell_off + n1 + n2;
                let max_local = page_size.saturating_sub(35);
                let avail = page.len().saturating_sub(rec_start);
                let take = (payload_len as usize).min(max_local).min(avail);
                if let Some(cols) = parse_record_columns(&page[rec_start..rec_start + take]) {
                    // sqlite_master columns: type, name, tbl_name, rootpage, sql
                    if cols.len() >= 4 {
                        if let (ColVal::Text(kind), ColVal::Text(name), ColVal::Int(root)) =
                            (&cols[0], &cols[1], &cols[3])
                        {
                            if kind == "table" && *root > 0 {
                                out.push((name.clone(), *root as u32));
                            }
                        }
                    }
                }
            }
        }
        0x05 => {
            // Table B-tree interior page
            if page.len() < hdr_off + 12 {
                return;
            }
            let right_child = u32::from_be_bytes([
                page[hdr_off + 8],
                page[hdr_off + 9],
                page[hdr_off + 10],
                page[hdr_off + 11],
            ]);
            let ptr_start = hdr_off + 12;
            for i in 0..cell_count {
                let p = ptr_start + i * 2;
                if p + 2 > page.len() {
                    break;
                }
                let cell_off = u16::from_be_bytes([page[p], page[p + 1]]) as usize;
                if cell_off + 4 > page.len() {
                    continue;
                }
                let child = u32::from_be_bytes([
                    page[cell_off],
                    page[cell_off + 1],
                    page[cell_off + 2],
                    page[cell_off + 3],
                ]);
                collect_schema_tables(bytes, page_size, child, depth + 1, out);
            }
            collect_schema_tables(bytes, page_size, right_child, depth + 1, out);
        }
        _ => {}
    }
}

fn count_table_rows(bytes: &[u8], page_size: usize, page_no: u32, depth: u32) -> u64 {
    if depth > 24 {
        return 0;
    }
    let Some(page) = page_slice(bytes, page_size, page_no) else {
        return 0;
    };
    let hdr_off = if page_no == 1 { 100 } else { 0 };
    if page.len() < hdr_off + 8 {
        return 0;
    }
    let page_type = page[hdr_off];
    let cell_count = u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]) as usize;
    match page_type {
        0x0d => cell_count as u64,
        0x05 => {
            if page.len() < hdr_off + 12 {
                return 0;
            }
            let right_child = u32::from_be_bytes([
                page[hdr_off + 8],
                page[hdr_off + 9],
                page[hdr_off + 10],
                page[hdr_off + 11],
            ]);
            let ptr_start = hdr_off + 12;
            let mut total: u64 = 0;
            for i in 0..cell_count {
                let p = ptr_start + i * 2;
                if p + 2 > page.len() {
                    break;
                }
                let cell_off = u16::from_be_bytes([page[p], page[p + 1]]) as usize;
                if cell_off + 4 > page.len() {
                    continue;
                }
                let child = u32::from_be_bytes([
                    page[cell_off],
                    page[cell_off + 1],
                    page[cell_off + 2],
                    page[cell_off + 3],
                ]);
                total += count_table_rows(bytes, page_size, child, depth + 1);
            }
            total + count_table_rows(bytes, page_size, right_child, depth + 1)
        }
        _ => 0,
    }
}

/// Encode a `SqliteSummary` compactly into a single-line string for snapshot manifests.
pub fn encode_summary(s: &SqliteSummary) -> String {
    let mut parts = Vec::new();
    for (k, v) in &s.tables {
        parts.push(format!("{}={}", k.replace([';', ',', '='], "_"), v));
    }
    format!(
        "{},{},{},{},{},{}",
        s.page_size,
        s.page_count,
        s.change_counter,
        s.schema_cookie,
        s.journal_mode,
        parts.join(";")
    )
}

pub fn decode_summary(raw: &str) -> Option<SqliteSummary> {
    let mut it = raw.splitn(6, ',');
    let page_size = it.next()?.parse().ok()?;
    let page_count = it.next()?.parse().ok()?;
    let change_counter = it.next()?.parse().ok()?;
    let schema_cookie = it.next()?.parse().ok()?;
    let journal_mode = it.next()?.to_string();
    let tables_raw = it.next().unwrap_or("");
    let mut tables = BTreeMap::new();
    if !tables_raw.is_empty() {
        for pair in tables_raw.split(';') {
            if let Some((k, v)) = pair.split_once('=') {
                if let Ok(n) = v.parse::<u64>() {
                    tables.insert(k.to_string(), n);
                }
            }
        }
    }
    Some(SqliteSummary {
        page_size,
        page_count,
        change_counter,
        schema_cookie,
        journal_mode,
        tables,
    })
}

/// Build a valid, minimal 2-page SQLite3 database in pure Rust (for self-tests & benchmarks).
pub fn build_synthetic_sqlite(table_name: &str, row_count: usize, change_counter: u32) -> Vec<u8> {
    let page_size: usize = 4096;
    let mut db = vec![0u8; page_size * 2];

    // Page 1 header (100 bytes)
    db[..16].copy_from_slice(SQLITE_MAGIC);
    db[16..18].copy_from_slice(&(page_size as u16).to_be_bytes());
    db[18] = 1; // write version
    db[19] = 1; // read version
    db[20] = 0; // reserved
    db[21] = 64;
    db[22] = 32;
    db[23] = 32;
    db[24..28].copy_from_slice(&change_counter.to_be_bytes());
    db[28..32].copy_from_slice(&2u32.to_be_bytes()); // page_count = 2
    db[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
    db[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format 4
    db[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8

    // Build sqlite_master record pointing table_name -> rootpage 2
    let sql = format!(
        "CREATE TABLE {}(id INTEGER PRIMARY KEY, val TEXT)",
        table_name
    );
    let rec = encode_sqlite_master_record("table", table_name, table_name, 2, &sql);
    let mut cell = Vec::new();
    write_varint(&mut cell, rec.len() as u64);
    write_varint(&mut cell, 1); // rowid = 1
    cell.extend_from_slice(&rec);

    let cell_off = page_size - cell.len();
    db[cell_off..page_size].copy_from_slice(&cell);

    // Page 1 B-tree leaf header at offset 100
    db[100] = 0x0d; // leaf table
    db[103..105].copy_from_slice(&1u16.to_be_bytes()); // 1 cell
    db[105..107].copy_from_slice(&(cell_off as u16).to_be_bytes());
    db[108..110].copy_from_slice(&(cell_off as u16).to_be_bytes());

    // Page 2 B-tree leaf table containing `row_count` rows
    let p2 = page_size;
    db[p2] = 0x0d;
    let max_rows = row_count.min(200);
    db[p2 + 3..p2 + 5].copy_from_slice(&(max_rows as u16).to_be_bytes());
    let mut cursor = page_size;
    for i in 0..max_rows {
        let mut r = Vec::new();
        let val = format!("row-{}", i + 1);
        let st_text = (val.len() * 2 + 13) as u64;
        let mut hdr = Vec::new();
        write_varint(&mut hdr, 0); // placeholder
        let mut st_buf = Vec::new();
        write_varint(&mut st_buf, 0); // NULL for integer pk alias
        write_varint(&mut st_buf, st_text);
        let hlen = 1 + st_buf.len();
        r.push(hlen as u8);
        r.extend_from_slice(&st_buf);
        r.extend_from_slice(val.as_bytes());

        let mut c = Vec::new();
        write_varint(&mut c, r.len() as u64);
        write_varint(&mut c, (i + 1) as u64);
        c.extend_from_slice(&r);

        cursor -= c.len();
        db[p2 + cursor..p2 + cursor + c.len()].copy_from_slice(&c);
        let ptr_pos = p2 + 8 + i * 2;
        db[ptr_pos..ptr_pos + 2].copy_from_slice(&(cursor as u16).to_be_bytes());
    }
    db[p2 + 5..p2 + 7].copy_from_slice(&(cursor as u16).to_be_bytes());
    db
}

fn encode_sqlite_master_record(
    kind: &str,
    name: &str,
    tbl: &str,
    rootpage: u8,
    sql: &str,
) -> Vec<u8> {
    let mut st = Vec::new();
    write_varint(&mut st, (kind.len() * 2 + 13) as u64);
    write_varint(&mut st, (name.len() * 2 + 13) as u64);
    write_varint(&mut st, (tbl.len() * 2 + 13) as u64);
    write_varint(&mut st, 1); // 1-byte signed int
    write_varint(&mut st, (sql.len() * 2 + 13) as u64);

    let mut hdr_len_bytes = Vec::new();
    write_varint(&mut hdr_len_bytes, (st.len() + 1) as u64);
    let mut total_hdr = Vec::new();
    let expected = st.len() + hdr_len_bytes.len();
    write_varint(&mut total_hdr, expected as u64);
    total_hdr.extend_from_slice(&st);

    let mut out = total_hdr;
    out.extend_from_slice(kind.as_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(tbl.as_bytes());
    out.push(rootpage);
    out.extend_from_slice(sql.as_bytes());
    out
}

fn write_varint(out: &mut Vec<u8>, v: u64) {
    if v < 0x80 {
        out.push(v as u8);
        return;
    }
    let mut tmp = [0u8; 9];
    let mut n = 0;
    let mut x = v;
    tmp[0] = (x & 0x7f) as u8;
    x >>= 7;
    n += 1;
    while x > 0 && n < 9 {
        tmp[n] = ((x & 0x7f) as u8) | 0x80;
        x >>= 7;
        n += 1;
    }
    for i in (0..n).rev() {
        out.push(tmp[i]);
    }
}
