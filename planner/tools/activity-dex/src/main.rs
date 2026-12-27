//! Host-only writer for a fixed, four-class DEX 035 (Android 9+).
//! Format: https://source.android.com/docs/core/runtime/dex-format
//! No parser, input bytecode, source compiler or runtime code generation.
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};

const HEADER: u32 = 0x70;
const ACTIVITY: &str = "Landroid/app/NativeActivity;";
const SERVICE: &str = "Landroid/app/Service;";
const RECEIVER: &str = "Landroid/content/BroadcastReceiver;";
const CONTEXT: &str = "Landroid/content/Context;";
const INTENT: &str = "Landroid/content/Intent;";
const BINDER: &str = "Landroid/os/IBinder;";
const STRING: &str = "Ljava/lang/String;";
const SYSTEM: &str = "Ljava/lang/System;";
const ASSISTANT: &str = "Lorg/misterreds/dayvector/AssistantService;";
const DOCUMENT: &str = "Lorg/misterreds/dayvector/DocumentActivity;";
const ALARM: &str = "Lorg/misterreds/dayvector/ReminderReceiver;";
const BACK: &str = "Lorg/misterreds/dayvector/BackHandler;";
const OBJECT: &str = "Ljava/lang/Object;";
const BACK_INTERFACE: &str = "Landroid/window/OnBackInvokedCallback;";
const LIB: &str = "planner_android_native";
type Proto = (&'static str, &'static [&'static str]);
type Method = (&'static str, &'static str, Proto);
const INIT: Proto = ("V", &[]);
const LOAD: Method = (SYSTEM, "loadLibrary", ("V", &[STRING]));
const CLASSES: [(&str, &str); 4] = [
    (ASSISTANT, SERVICE),
    (BACK, OBJECT),
    (DOCUMENT, ACTIVITY),
    (ALARM, RECEIVER),
];
const NATIVE: [(Method, u32); 8] = [
    ((ASSISTANT, "onBind", (BINDER, &[INTENT])), 0x101),
    (
        (ASSISTANT, "onStartCommand", ("I", &[INTENT, "I", "I"])),
        0x101,
    ),
    ((ASSISTANT, "onTimeout", ("V", &["I", "I"])), 0x101),
    (
        (DOCUMENT, "onActivityResult", ("V", &["I", "I", INTENT])),
        0x104,
    ),
    ((BACK, "onBackInvoked", INIT), 0x101),
    ((DOCUMENT, "onBackPressed", INIT), 0x101),
    ((DOCUMENT, "onNewIntent", ("V", &[INTENT])), 0x104),
    ((ALARM, "onReceive", ("V", &[CONTEXT, INTENT])), 0x101),
];
fn short((ret, args): Proto) -> String {
    std::iter::once(ret)
        .chain(args.iter().copied())
        .map(|s| s.chars().next().unwrap())
        .collect()
}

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
    use std::collections::{BTreeMap, BTreeSet};
    let mut methods = vec![LOAD, (ALARM, "<clinit>", INIT)];
    for (class, parent) in CLASSES {
        methods.extend([(class, "<init>", INIT), (parent, "<init>", INIT)]);
    }
    methods.extend(NATIVE.map(|(m, _)| m));
    methods.sort();
    let method = |m: Method| methods.binary_search(&m).unwrap() as u16;
    let protos = methods
        .iter()
        .map(|m| m.2)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let types = methods
        .iter()
        .flat_map(|&(class, _, (ret, args))| [class, ret].into_iter().chain(args.iter().copied()))
        .chain([BACK_INTERFACE])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let ty = |name: &str| types.binary_search(&name).unwrap() as u16;
    let strings = types
        .iter()
        .copied()
        .chain(methods.iter().map(|m| m.1))
        .chain([LIB])
        .map(str::to_owned)
        .chain(protos.iter().copied().map(short))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let string = |s: &str| strings.binary_search_by(|k| k.as_str().cmp(s)).unwrap() as u32;
    let types_at = HEADER + strings.len() as u32 * 4;
    let protos_at = types_at + types.len() as u32 * 4;
    let methods_at = protos_at + protos.len() as u32 * 12;
    let classes_at = methods_at + methods.len() as u32 * 8;
    let data = classes_at + CLASSES.len() as u32 * 32;
    let mut d = Dex(vec![0; data as usize]);
    for (i, s) in strings.iter().enumerate() {
        assert!(s.is_ascii() && !s.contains('\0'));
        d.put(HEADER + 4 * i as u32, d.pos());
        d.uleb(s.len() as u32);
        d.0.extend_from_slice(s.as_bytes());
        d.0.push(0);
    }
    d.align();
    let params = d.pos();
    let mut lists = BTreeMap::new();
    for &(_, args) in &protos {
        if args.is_empty() || lists.contains_key(args) {
            continue;
        }
        lists.insert(args, d.pos());
        d.words(&[args.len() as u32]);
        for name in args {
            d.shorts(&[ty(name)]);
        }
        d.align();
    }
    // Loaded only on API 33+. Legacy Activity remains independently loadable.
    let back_interfaces = d.pos();
    d.words(&[1]);
    d.shorts(&[ty(BACK_INTERFACE)]);
    d.align();
    let constructor = d.pos();
    for (_, parent) in CLASSES {
        d.shorts(&[1, 1, 1, 0]);
        d.words(&[0, 4]);
        d.shorts(&[0x1070, method((parent, "<init>", INIT)), 0, 0x000e]);
    }
    // A broadcast may be the first entry after reboot, before NativeActivity.
    // const-string v0, LIB; invoke-static {v0}, System.loadLibrary; return-void
    let clinit = d.pos();
    d.shorts(&[1, 0, 1, 0]);
    d.words(&[0, 6]);
    d.shorts(&[0x001a, string(LIB) as u16, 0x1071, method(LOAD), 0, 0x000e]);
    let class_data = d.pos();
    let mut offsets = vec![];
    for (i, (class, _)) in CLASSES.into_iter().enumerate() {
        offsets.push(d.pos());
        let mut native = NATIVE
            .iter()
            .filter(|(m, _)| m.0 == class)
            .copied()
            .collect::<Vec<_>>();
        native.sort();
        for v in [0, 0, 1 + u32::from(class == ALARM), native.len() as u32] {
            d.uleb(v);
        }
        let mut last = 0;
        if class == ALARM {
            last = u32::from(method((class, "<clinit>", INIT)));
            d.uleb(last);
            d.uleb(0x10008);
            d.uleb(clinit);
        }
        d.uleb(u32::from(method((class, "<init>", INIT))) - last);
        d.uleb(0x10001);
        d.uleb(constructor + i as u32 * 24);
        last = 0;
        for (m, flags) in native {
            let index = u32::from(method(m));
            d.uleb(index - last);
            d.uleb(flags);
            d.uleb(0);
            last = index;
        }
    }
    d.align();
    let map = d.pos();
    let sections = [
        (0x0000, 1, 0),
        (0x0001, strings.len() as u32, HEADER),
        (0x0002, types.len() as u32, types_at),
        (0x0003, protos.len() as u32, protos_at),
        (0x0005, methods.len() as u32, methods_at),
        (0x0006, CLASSES.len() as u32, classes_at),
        (0x2002, strings.len() as u32, data),
        (0x1001, lists.len() as u32 + 1, params),
        (0x2001, CLASSES.len() as u32 + 1, constructor),
        (0x2000, CLASSES.len() as u32, class_data),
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
        }
        head.words(&[*count, *offset]);
    }
    head.words(&[size - data, data]);
    d.0[..HEADER as usize].copy_from_slice(&head.0);
    let mut ids = Dex::default();
    for &name in &types {
        ids.words(&[string(name)]);
    }
    for &p in &protos {
        ids.words(&[
            string(&short(p)),
            u32::from(ty(p.0)),
            lists.get(p.1).copied().unwrap_or(0),
        ]);
    }
    for (class, name, proto) in &methods {
        ids.shorts(&[ty(class), protos.binary_search(proto).unwrap() as u16]);
        ids.words(&[string(name)]);
    }
    for ((class, parent), offset) in CLASSES.into_iter().zip(offsets) {
        ids.words(&[
            ty(class) as u32,
            0x11,
            ty(parent) as u32,
            if class == BACK { back_interfaces } else { 0 },
            u32::MAX,
            0,
            offset,
            0,
        ]);
    }
    d.0[types_at as usize..data as usize].copy_from_slice(&ids.0);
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
    fn only_four_constructors_and_receiver_loader() {
        let dex = generate();
        assert_eq!(dex, generate());
        assert!(dex.len() < 1900);
        let read = |i: usize| u32::from_le_bytes(dex[i..i + 4].try_into().unwrap());
        assert_eq!(read(32), dex.len() as u32);
        assert_eq!(read(96), 4);
        assert_eq!(read(88), 18);
        let map = read(52) as usize;
        let code = (0..read(map) as usize)
            .map(|n| map + 4 + n * 12)
            .find(|&i| read(i) == 0x2001)
            .unwrap();
        assert_eq!(read(code + 4), 5);
        let start = read(code + 8) as usize;
        for i in 0..4 {
            let base = start + i * 24;
            assert_eq!(read(base + 12), 4);
            assert_eq!(read(base + 16) & 65535, 0x1070);
            assert_eq!(read(base + 20), 0xe0000);
        }
        assert_eq!(read(start + 96 + 12), 6);
        assert_eq!(read(start + 96 + 16) & 65535, 0x001a);
        assert_eq!(read(start + 96 + 20) & 65535, 0x1071);
        assert_eq!(read(start + 96 + 24), 0xe0000);
    }
}
