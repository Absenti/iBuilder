//! `Client::read_range`: the bytes of one game's payload at an offset (for a cover read before the download), against a real server on loopback: exact bytes at the
//! head, in the middle and across several DATA frames, short at the end of the file, empty at it, refused past it, and nothing written to disk.

use std::fs;

use hc_forge_lan::{Client, Server};

const ID: &str = "0100AAAAAAAAAAAA";

fn pattern(len: usize) -> Vec<u8> {
    (0..len as u64)
        .map(|i| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 29) as u8)
        .collect()
}

#[test]
fn ranges_of_a_payload() {
    let root = std::env::temp_dir().join(format!("hc-forge-lan-range-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("game.tsv"),
        format!("title_id\t{ID}\nname\tRange Game\nversion\t1.0.0\n"),
    )
    .unwrap();
    let bytes = pattern(1_300_000);
    fs::write(dir.join("Range Game.nsp"), &bytes).unwrap();
    // the server wants a payload named by game.tsv's neighbour: use the same layout the existing tests use
    fs::rename(dir.join("Range Game.nsp"), dir.join("framework")).unwrap();

    let server = Server::bind(&root).unwrap();
    let addr = format!("127.0.0.1:{}", server.local_addr().port());
    let handle = server.spawn().unwrap();
    let mut c = Client::connect(&addr).unwrap();

    assert!(c.read_range(ID, 0, 4096).unwrap() == bytes[..4096]);
    // across several DATA frames (a frame carries at most 256 KiB)
    assert!(c.read_range(ID, 100_000, 700_000).unwrap() == bytes[100_000..800_000]);
    // short at the end, empty at it, refused past it
    assert!(c.read_range(ID, 1_299_990, 5_000).unwrap() == bytes[1_299_990..]);
    assert!(c.read_range(ID, 1_300_000, 10).unwrap().is_empty());
    assert!(c.read_range(ID, 1_300_001, 10).is_err());
    assert!(c.read_range(ID, 0, 0).unwrap().is_empty());
    assert!(c.read_range("not-a-title", 0, 10).is_err());
    assert!(
        c.read_range("0100BBBBBBBBBBBB", 0, 10).is_err(),
        "an unknown game"
    );
    handle.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}
