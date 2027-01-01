// SPDX-License-Identifier: MIT
//! Check the active SDK's Darwin layouts before either scheduler runs.
//! Clang emits the actual byte offsets, including nested register fields.
use std::{collections::HashMap, env, fs};

fn record<'a>(layouts: &'a str, name: &str) -> &'a str {
    let header = format!("0 | struct {name}\n");
    layouts
        .split_once(&header)
        .unwrap_or_else(|| panic!("missing SDK struct {name}"))
        .1
        .split("\n\n")
        .next()
        .unwrap()
}

fn size(layouts: &str, name: &str) -> usize {
    let (_, size) = record(layouts, name).split_once("[sizeof=").unwrap();
    size.split_once(',').unwrap().0.parse().unwrap()
}

fn offset(layouts: &str, name: &str, field: &str) -> usize {
    record(layouts, name)
        .lines()
        .find(|line| line.split_whitespace().last() == Some(field))
        .unwrap_or_else(|| panic!("missing SDK field {name}.{field}"))
        .split_once('|')
        .unwrap()
        .0
        .trim()
        .parse()
        .unwrap()
}

fn main() {
    let mut args = env::args_os().skip(1);
    let layouts = fs::read_to_string(args.next().unwrap()).unwrap();
    let declarations = fs::read_to_string(args.next().unwrap()).unwrap();
    let macros: HashMap<_, _> = declarations
        .lines()
        .filter_map(|line| line.strip_prefix("#define ")?.split_once(' '))
        .collect();
    let number = |name: &str| -> u32 {
        let text = macros[name];
        match text.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).unwrap(),
            None => text.parse().unwrap(),
        }
    };
    // The host reads these globals and the guest module directly.
    assert_eq!(size(&layouts, "dm_flags"), 24);
    let module = layouts
        .split("\n\n")
        .find(|layout| layout.contains("struct arm32_mod_desc arm32_desc"))
        .unwrap();
    assert!(module.contains("[sizeof=2616, align=8]"));
    assert_eq!(size(&layouts, "timespec"), 16);
    assert_eq!(offset(&layouts, "timespec", "tv_nsec"), 8);
    assert_eq!(number("__SIZEOF_LONG__"), 8);
    assert!(declarations.contains("typedef unsigned long __darwin_pthread_key_t;"));
    assert!(declarations.contains("typedef __darwin_pthread_key_t pthread_key_t;"));
    for (ty, bytes) in [
        ("pthread_attr_t", 64),
        ("pthread_cond_t", 48),
        ("pthread_mutex_t", 64),
    ] {
        let tag = format!("_opaque_{ty}");
        assert!(declarations.contains(&format!("typedef struct {tag} __darwin_{ty};")));
        assert!(declarations.contains(&format!("typedef __darwin_{ty} {ty};")));
        assert_eq!(size(&layouts, &tag), bytes, "{ty}");
    }
    assert_eq!(number("PTHREAD_CREATE_DETACHED"), 2);
    assert_eq!(number("_PTHREAD_MUTEX_SIG_init"), 0x32aaaba7);
    assert_eq!(number("_PTHREAD_COND_SIG_init"), 0x3cb0b1bb);
    assert!(declarations.contains("typedef struct __darwin_ucontext ucontext_t;"));
    assert_eq!(offset(&layouts, "__darwin_ucontext", "uc_mcontext"), 48);
    assert_eq!(size(&layouts, "sigaction"), 16);
    for (field, expected) in [("__pc", 272), ("__v", 288), ("__fpsr", 800)] {
        assert_eq!(
            offset(&layouts, "__darwin_mcontext64", field),
            expected,
            "{field}"
        );
    }
    assert_eq!(number("SIGUSR2"), 31);
    assert_eq!(
        number("SA_SIGINFO") | number("SA_RESTART") | number("SA_ONSTACK"),
        0x43
    );

    // Both Mach counts are macros expressed in 32-bit words. Check the
    // expression as well as its operands so a changed definition fails.
    assert!(declarations.contains("typedef unsigned int uint32_t;"));
    assert!(declarations.contains("typedef unsigned int __darwin_natural_t;"));
    assert!(declarations.contains("typedef __darwin_natural_t natural_t;"));
    assert_eq!(number("__SIZEOF_INT__"), 4);
    for (name, flavor, tag, ty, unit, count) in [
        (
            "ARM_THREAD_STATE64",
            6,
            "__darwin_arm_thread_state64",
            "arm_thread_state64_t",
            "uint32_t",
            68,
        ),
        (
            "THREAD_BASIC_INFO",
            3,
            "thread_basic_info",
            "thread_basic_info_data_t",
            "natural_t",
            10,
        ),
    ] {
        assert_eq!(number(name), flavor);
        assert!(declarations.contains(&format!("typedef struct {tag} {ty};")));
        let expr = macros[format!("{name}_COUNT").as_str()]
            .split_whitespace()
            .collect::<String>();
        assert_eq!(
            expr,
            format!("((mach_msg_type_number_t)(sizeof({ty})/sizeof({unit})))")
        );
        assert_eq!(size(&layouts, tag), count * 4);
    }
    assert_eq!(number("ETIMEDOUT"), 60);
    for (name, value) in [("CLOCK_REALTIME", 0), ("CLOCK_MONOTONIC_RAW", 4)] {
        let tag = macros[name];
        let line = declarations
            .lines()
            .find(|l| l.split_whitespace().next() == Some(tag))
            .unwrap();
        assert_eq!(
            line.rsplit_once('=')
                .unwrap()
                .1
                .trim()
                .trim_end_matches(','),
            value.to_string()
        );
    }
}
