//! The parallel CSV reader reads every input exactly as the serial reader
//! does (rmp #216): the same header outcome, the same records, fields,
//! invalid records and line numbers, in the same order, whatever the
//! quotes, line breaks, empty lines and byte order marks of the input.

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::super::csv::{read_file_for_tests, read_parallel_for_tests};
use super::*;

/// What a reader gave: each record's line and fields, or its invalid
/// record's text, then its outcome.
type Read = (Vec<(u64, Result<Vec<String>, String>)>, Result<(), String>);

fn serial(data: &[u8]) -> Read {
    let mut out = Vec::new();
    let r = read_file_for_tests(data, &mut |line, item| out.push((line, item)));
    (out, r.map_err(|e| e.to_string()))
}

fn parallel(e: &Engine, data: &[u8], workers: usize) -> Read {
    let mut out = Vec::new();
    let r = read_parallel_for_tests(e, data, workers, &mut |line, item| out.push((line, item)));
    (out, r.map_err(|e| e.to_string()))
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
fn the_parallel_reader_reads_as_the_serial_reader() {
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
        let want = serial(data);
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
    let want = serial(&v);
    assert!(want.0.len() == 300 && want.1.is_ok());
    assert_eq!(parallel(&e, &v, 4), want);
}
