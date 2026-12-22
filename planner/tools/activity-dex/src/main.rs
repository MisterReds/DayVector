//! Host-only writer for a fixed, two-class DEX 035 (Android 9+).
//! Format: https://source.android.com/docs/core/runtime/dex-format
//! No parser, input bytecode, source compiler or runtime code generation.
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};

const STRINGS: [&str; 19] = [
    "<init>",
    "I",
    "ILII",
    "LL",
    "Landroid/app/NativeActivity;",
    "Landroid/app/Service;",
    "Landroid/content/Intent;",
    "Landroid/os/IBinder;",
    "Lorg/misterreds/dayvector/AssistantService;",
    "Lorg/misterreds/dayvector/DocumentActivity;",
    "V",
    "VII",
    "VIIL",
    "VL",
    "onActivityResult",
    "onBind",
    "onNewIntent",
    "onStartCommand",
    "onTimeout",
];
const HEADER: u32 = 0x70;
const TYPES: u32 = HEADER + STRINGS.len() as u32 * 4;
const PROTOS: u32 = TYPES + 8 * 4;
const METHODS: u32 = PROTOS + 6 * 12;
const CLASSES: u32 = METHODS + 9 * 8;
const DATA: u32 = CLASSES + 2 * 32;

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
    // Types in order: int, NativeActivity, Service, Intent, IBinder,
    // AssistantService, DocumentActivity, void.
    let params = d.pos();
    let mut lists = Vec::new();
    for args in [&[3, 0, 0][..], &[3], &[0, 0], &[0, 0, 3]] {
        lists.push(d.pos());
        d.words(&[args.len() as u32]);
        d.shorts(args);
        d.align();
    }
    let constructor = d.pos();
    for parent in [1, 0] {
        d.shorts(&[1, 1, 1, 0]);
        d.words(&[0, 4]);
        d.shorts(&[0x1070, parent, 0, 0x000e]); // invoke-direct super(); return-void
    }
    let service = d.pos();
    // Method indices in each list are delta encoded. Overrides have no code items.
    for n in [
        0,
        0,
        1,
        3,
        2,
        0x10001,
        constructor,
        3,
        0x101,
        0,
        1,
        0x101,
        0,
        1,
        0x101,
        0,
    ] {
        d.uleb(n);
    }
    let activity = d.pos();
    for n in [
        0,
        0,
        1,
        2,
        6,
        0x10001,
        constructor + 24,
        7,
        0x104,
        0,
        1,
        0x104,
        0,
    ] {
        d.uleb(n);
    }
    d.align();
    let map = d.pos();
    let sections = [
        (0x0000, 1, 0),
        (0x0001, STRINGS.len() as u32, HEADER),
        (0x0002, 8, TYPES),
        (0x0003, 6, PROTOS),
        (0x0005, 9, METHODS),
        (0x0006, 2, CLASSES),
        (0x2002, STRINGS.len() as u32, strings),
        (0x1001, 4, params),
        (0x2001, 2, constructor),
        (0x2000, 2, service),
        (0x1000, 1, map),
    ];
    d.words(&[sections.len() as u32]);
    for (kind, count, offset) in sections {
        d.words(&[kind, count, offset]);
    }
    let size = d.pos();
    let mut head = Dex(b"dex\n035\0".to_vec());
    head.0.resize(32, 0);
    head.words(&[size, HEADER, 0x12345678, 0, 0, map]);
    for (kind, count, offset) in &sections[1..6] {
        if *kind == 5 {
            head.words(&[0, 0]);
        } // field_ids
        head.words(&[*count, *offset]);
    }
    head.words(&[size - DATA, DATA]);
    d.0[..HEADER as usize].copy_from_slice(&head.0);
    let mut ids = Dex::default();
    ids.words(&[1, 4, 5, 6, 7, 8, 9, 10]);
    ids.words(&[
        2, 0, lists[0], 3, 4, lists[1], 10, 7, 0, 11, 7, lists[2], 12, 7, lists[3], 13, 7, lists[1],
    ]);
    for (class, proto, name) in [
        (1, 2, 0),
        (2, 2, 0),
        (5, 2, 0),
        (5, 1, 15),
        (5, 0, 17),
        (5, 3, 18),
        (6, 2, 0),
        (6, 4, 14),
        (6, 5, 16),
    ] {
        ids.shorts(&[class, proto]);
        ids.words(&[name]);
    }
    ids.words(&[5, 0x11, 2, 0, u32::MAX, 0, service, 0]);
    ids.words(&[6, 0x11, 1, 0, u32::MAX, 0, activity, 0]);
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
    fn only_activity_and_service() {
        let dex = generate();
        assert!(STRINGS.windows(2).all(|s| s[0] < s[1]));
        assert_eq!(dex, generate());
        assert!(dex.len() < 1200);
        let read = |i: usize| u32::from_le_bytes(dex[i..i + 4].try_into().unwrap());
        assert_eq!(read(32), dex.len() as u32);
        assert_eq!(read(96), 2); // class_defs_size
        assert_eq!(read(88), 9);
        assert_eq!(read(CLASSES as usize + 8), 2);
        assert_eq!(read(CLASSES as usize + 40), 1); // NativeActivity
        let map = read(52) as usize;
        let code = (0..read(map) as usize)
            .map(|n| map + 4 + n * 12)
            .find(|&i| read(i) == 0x2001)
            .unwrap();
        assert_eq!(read(code + 4), 2);
        let start = read(code + 8) as usize;
        assert_eq!(read(start + 12), 4);
        assert_eq!(read(start + 16), 0x11070);
        let start = start + 24;
        assert_eq!(
            &dex[start + 16..start + 24],
            &[0x70, 0x10, 0, 0, 0, 0, 0x0e, 0]
        );
    }
}
