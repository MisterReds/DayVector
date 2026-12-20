//! Host-only writer for a fixed, single-class DEX 035 (Android 9+).
//! Format: https://source.android.com/docs/core/runtime/dex-format
//! No parser, input bytecode, source compiler or runtime code generation.
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};

const STRINGS: [&str; 8] = [
    "<init>",
    "I",
    "Landroid/app/NativeActivity;",
    "Landroid/content/Intent;",
    "Lorg/misterreds/dayvector/DocumentActivity;",
    "V",
    "VIIL",
    "onActivityResult",
];
const HEADER: u32 = 0x70;
const TYPES: u32 = HEADER + 8 * 4;
const PROTOS: u32 = TYPES + 5 * 4;
const METHODS: u32 = PROTOS + 2 * 12;
const CLASSES: u32 = METHODS + 3 * 8;
const DATA: u32 = CLASSES + 32;

#[derive(Default)]
struct Dex(Vec<u8>);
impl Dex {
    fn pos(&self) -> u32 {
        self.0.len() as u32
    }
    fn align(&mut self) {
        while !self.pos().is_multiple_of(4) {
            self.0.push(0);
        }
    }
    fn put(&mut self, pos: u32, value: u32) {
        self.0[pos as usize..pos as usize + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn shorts(&mut self, values: &[u16]) {
        for v in values {
            self.0.extend(v.to_le_bytes());
        }
    }
    fn words(&mut self, values: &[u32]) {
        for v in values {
            self.0.extend(v.to_le_bytes());
        }
    }
    fn uleb(&mut self, mut v: u32) {
        while v >= 128 {
            self.0.push(0x80 | (v as u8 & 127));
            v >>= 7;
        }
        self.0.push(v as u8);
    }
}
fn generate() -> Vec<u8> {
    let mut d = Dex(vec![0; DATA as usize]);
    let strings = d.pos();
    for (i, s) in STRINGS.iter().enumerate() {
        assert!(s.is_ascii() && !s.contains('\0'));
        d.put(HEADER + 4 * i as u32, d.pos());
        d.uleb(s.len() as u32);
        d.0.extend_from_slice(s.as_bytes());
        d.0.push(0);
    }
    d.align();
    // Type indices: 0=int, 1=NativeActivity, 2=Intent, 3=DocumentActivity, 4=void.
    let params = d.pos();
    d.words(&[3]);
    d.shorts(&[0, 0, 2]);
    d.align();
    let constructor = d.pos();
    d.shorts(&[1, 1, 1, 0]); // registers, incoming, outgoing, try blocks
    d.words(&[0, 4]); // no debug info, four 16-bit code units
    d.shorts(&[0x1070, 0, 0, 0x000e]); // invoke-direct {v0}, NativeActivity.<init>(); return-void
    let members = d.pos();
    for n in [
        0,
        0,
        1,
        1, // no fields, one direct method, one virtual method
        1,
        0x10001,
        constructor, // public constructor
        2,
        0x104,
        0,
    ] {
        // protected native onActivityResult, no code item
        d.uleb(n);
    }
    d.align();
    let map = d.pos();
    let sections = [
        (0x0000, 1, 0),
        (0x0001, 8, HEADER),
        (0x0002, 5, TYPES),
        (0x0003, 2, PROTOS),
        (0x0005, 3, METHODS),
        (0x0006, 1, CLASSES),
        (0x2002, 8, strings),
        (0x1001, 1, params),
        (0x2001, 1, constructor),
        (0x2000, 1, members),
        (0x1000, 1, map),
    ];
    d.words(&[sections.len() as u32]);
    for (kind, count, offset) in sections {
        d.words(&[kind, count, offset]);
    }
    let size = d.pos();
    let mut head = Dex(b"dex\n035\0".to_vec());
    head.0.resize(32, 0);
    head.words(&[
        size,
        HEADER,
        0x12345678,
        0,
        0,
        map,
        8,
        HEADER,
        5,
        TYPES,
        2,
        PROTOS,
        0,
        0,
        3,
        METHODS,
        1,
        CLASSES,
        size - DATA,
        DATA,
    ]);
    d.0[..HEADER as usize].copy_from_slice(&head.0);
    let mut ids = Dex::default();
    ids.words(&[1, 2, 3, 4, 5]); // type_ids
    ids.words(&[5, 4, 0, 6, 4, params]); // proto_ids
    for (class, proto, name) in [(1, 0, 0), (3, 0, 0), (3, 1, 7)] {
        ids.shorts(&[class, proto]);
        ids.words(&[name]);
    }
    ids.words(&[3, 0x11, 1, 0, u32::MAX, 0, members, 0]); // public final, extends NativeActivity
    d.0[TYPES as usize..DATA as usize].copy_from_slice(&ids.0);
    // The DEX 035 file header mandates SHA-1 and Adler-32.
    let signature = digest(&SHA1_FOR_LEGACY_USE_ONLY, &d.0[32..]);
    d.0[12..32].copy_from_slice(signature.as_ref());
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &d.0[12..] {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    d.put(8, (b << 16) | a);
    d.0
}
fn main() -> std::io::Result<()> {
    let path = std::env::args_os().nth(1).expect("expected output path");
    std::fs::write(path, generate())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_single_activity() {
        let dex = generate();
        assert!(STRINGS.windows(2).all(|s| s[0] < s[1]));
        assert_eq!(dex, generate());
        assert_eq!(dex.len(), 572);
        let read = |i: usize| u32::from_le_bytes(dex[i..i + 4].try_into().unwrap());
        assert_eq!(read(32), dex.len() as u32);
        assert_eq!(read(96), 1); // class_defs_size
        assert_eq!(read(88), 3); // two constructors (super and own) and one override
        assert_eq!(read(CLASSES as usize + 8), 1); // NativeActivity
        let map = read(52) as usize;
        let code = (0..read(map) as usize)
            .map(|n| map + 4 + n * 12)
            .find(|&i| read(i) == 0x2001)
            .unwrap();
        assert_eq!(read(code + 4), 1);
        let start = read(code + 8) as usize;
        assert_eq!(read(start + 12), 4);
        assert_eq!(
            &dex[start + 16..start + 24],
            &[0x70, 0x10, 0, 0, 0, 0, 0x0e, 0]
        );
    }
}
