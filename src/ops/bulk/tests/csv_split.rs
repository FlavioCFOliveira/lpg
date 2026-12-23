//! The parallel CSV reader reads every input exactly as one pass over the
//! whole of it (rmp #216): the same header outcome, the same records,
//! fields, invalid records and line numbers, in the same order, whatever
//! the quotes, line breaks, empty lines and byte order marks of the input.
//! That pass reads the records and fields that the `csv` crate reads, and
//! refuses the quotes that the crate takes as they come (rmp #459).

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::super::csv::{Values, read_parallel_for_tests, read_whole_for_tests};
use super::*;

/// What a reader gave: each record's line and fields, or its invalid
/// record's text, then its outcome.
type Read = (Vec<(u64, Result<Values, String>)>, Result<(), String>);

fn whole(data: &[u8]) -> Read {
    let mut out = Vec::new();
    let r = read_whole_for_tests(data, &mut |line, item| out.push((line, item)));
    (out, r.map_err(|e| e.to_string()))
}

fn parallel(e: &Engine, data: &[u8], workers: usize) -> Read {
    let mut out = Vec::new();
    let r = read_parallel_for_tests(e, data, workers, &mut |line, item| out.push((line, item)));
    (out, r.map_err(|e| e.to_string()))
}

/// Compares `read` with the records of the `csv` crate: the same number of
/// them, on the lines where their text starts, with the same fields where
/// neither the field count nor the text is invalid.
fn assert_as_the_csv_crate(data: &[u8], read: &Read) {
    let mut rd = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(data);
    let mut records = rd.byte_records().map(Result::unwrap);
    let what = String::from_utf8_lossy(data);
    let Some(header) = records.next() else {
        assert!(read.0.is_empty() && read.1.is_err(), "{what:?}");
        return;
    };
    if read.0.is_empty() && read.1.is_err() {
        // A malformed header.
        return;
    }
    let records: Vec<::csv::ByteRecord> = records.collect();
    assert_eq!(records.len(), read.0.len(), "{what:?}");
    for (want, (line, got)) in records.iter().zip(&read.0) {
        // The crate counts the empty lines before a record as part of it.
        let at = want.position().unwrap().byte() as usize;
        let empty = data[at..].iter().take_while(|b| matches!(b, b'\n' | b'\r'));
        let before = &data[..at + empty.count()];
        let breaks = before.iter().filter(|b| **b == b'\n').count() as u64;
        assert_eq!(*line, breaks + 1, "{what:?}");
        let utf8 = want.iter().all(|f| std::str::from_utf8(f).is_ok());
        match got {
            Ok(values) => {
                let got = values.iter().map(|v| v.as_deref().unwrap_or("").as_bytes());
                assert!(got.eq(want.iter()), "{what:?}: {values:?}");
            }
            Err(why) if why.contains("quote") => {}
            Err(_) => assert!(want.len() != header.len() || !utf8, "{what:?}"),
        }
    }
}

/// Random CSV-like bytes over the characters that decide where records and
/// fields end, with byte order marks and bytes that are not UTF-8.
fn random_input(rng: &mut ChaCha8Rng) -> Vec<u8> {
    const PIECES: [&[u8]; 14] = [
        b"a",
        b"bc",
        b",",
        b",",
        b"\"",
        b"\"\"",
        b"\n",
        b"\r\n",
        b"\r",
        b"\n\n",
        b"\xef\xbb\xbf",
        b"\xff",
        b"x,y,z\n",
        b"\"q,\nr\",s\n",
    ];
    let n = rng.random_range(0..120);
    let mut v = Vec::new();
    if rng.random_bool(0.2) {
        v.extend_from_slice(b"\xef\xbb\xbf");
    }
    for _ in 0..n {
        v.extend_from_slice(PIECES[rng.random_range(0..PIECES.len())]);
    }
    v
}

#[test]
fn the_parallel_reader_reads_as_one_pass_over_the_input() {
    let (_d, e) = crate::tx::tests::db_with_cap(64 << 20);
    let mut rng = ChaCha8Rng::seed_from_u64(216);
    let fixed: [&[u8]; 12] = [
        b"",
        b"\xef\xbb\xbf",
        b"h1,h2\n",
        b"h1,h2",
        b"h1,h2\r\n1,2\r\n3,4\r\n\r\n5,6",
        b"h1,h2\n\xef\xbb\xbf1,2\n3,4\n",
        b"\xef\xbb\xbfh1,h2\n\n\n1,2\n\"a\nb\",c\nx\"y,z\n",
        b"h\n\"open\nquote never closed\n1\n2\n",
        b"h1,h2\r1,2\r3,4\r",
        b"h1,h2\n\"a\"\"b\",\"c\"d\n\"\"\"\",x\n",
        b"h1,h2\n1,2,3\n4\n\xff,5\n",
        b"\n\nh1,h2\n1,2\n",
    ];
    let mut inputs: Vec<Vec<u8>> = fixed.iter().map(|b| b.to_vec()).collect();
    for _ in 0..400 {
        inputs.push(random_input(&mut rng));
    }
    // Inputs larger than many chunks (`BATCH_BYTES` is 64 under test).
    for i in 0..20u32 {
        let mut v = b"id,name,text\n".to_vec();
        for j in 0..200u32 {
            v.extend_from_slice(
                format!("{j},n{i},\"t,{j}\n{}\"\n", "z".repeat((j % 90) as usize)).as_bytes(),
            );
        }
        inputs.push(v);
    }
    for (i, data) in inputs.iter().enumerate() {
        let want = whole(data);
        assert_as_the_csv_crate(data, &want);
        for workers in [1, 2, 5] {
            assert_eq!(
                parallel(&e, data, workers),
                want,
                "input {i} ({:?}) on {workers} workers",
                String::from_utf8_lossy(&data[..data.len().min(200)])
            );
        }
    }
}

/// With a cap too small for a window of chunks, the chunks are read on
/// the calling thread, with the same result.
#[test]
fn a_small_cap_reads_the_chunks_on_one_thread() {
    let (_d, e) = crate::tx::tests::db_with_cap(256 << 10);
    let mut v = b"a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t\n".to_vec();
    for j in 0..300u32 {
        v.extend_from_slice(format!("{j},\"x\ny\",{j}\n").as_bytes());
    }
    let want = whole(&v);
    assert!(want.0.len() == 300 && want.1.is_ok());
    assert_eq!(parallel(&e, &v, 4), want);
}

/// Quotes and empty fields, one record each: what the reader says of them.
#[test]
fn quotes_and_empty_fields_are_told_apart() {
    let read = |record: &str| {
        let (records, end) = whole(format!("a,b\n{record}").as_bytes());
        let item = records.into_iter().next().unwrap().1;
        (item, end.is_ok())
    };
    let text = |s: &str| Some(s.to_owned());
    for (record, want) in [
        ("\"\",", vec![text(""), None]),
        (",\"\"", vec![None, text("")]),
        (",", vec![None, None]),
        ("\"\"\"\",\"a\"\"b\"\n", vec![text("\""), text("a\"b")]),
        ("\"x\ny\",\"\r\n\"", vec![text("x\ny"), text("\r\n")]),
        ("x\"y\",\t\"\"", vec![text("x\"y\""), text("\t\"\"")]),
    ] {
        assert_eq!(read(record), (Ok(want), true), "{record:?}");
    }
    for (record, ends) in [
        ("\"x\"y,z", true),
        ("\"\"y,z", true),
        ("z,\"x\"\"\" \n", true),
        ("z,\"x", false),
        ("z,\"", false),
        ("z,\"x\"\"", false),
    ] {
        let (item, end) = read(record);
        assert!(item.unwrap_err().contains("quote"), "{record:?}");
        assert_eq!(end, ends, "{record:?}");
    }
}
