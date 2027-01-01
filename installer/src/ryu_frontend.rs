// SPDX-License-Identifier: MIT
//! Bind Maxwell and Ampere directly to their replay routines. The native
//! tables own instruction selection. Validate the exact delegate behind
//! each original row before removing the now-redundant wrappers.

#[path = "../../translator/src/dispatch_roots.rs"]
mod roots;

use crate::{hash, pinned};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{collections::HashMap, fmt::Write, fs, path::Path};

const MAXWELL: &str = "861fd989d564f6319be98348f62b56b92398af8135f23a8e0a462e058ce4cc99";
const AMPERE_HEADER: &str = "d0754cecfb9ad04f7e13894dabbd6df004b19ccbaec03fc88ab50cfcfa0a3404";
const DIAGNOSTICS: &str = "7d069f3a408020da57ef169871419a9e68fbf759855a803d33a87b208a78dcc6";

const TABLE: &str = r#"    static class AmpereTable
    {
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_amp_table")]
        private static extern int Load(ref ushort index, int slots, ref uint metadata, int rows,
            ref byte maxwell, int selectors, int callbacks);

        private static readonly ushort[] Slots = new ushort[4096];
        private static readonly uint[] Metadata = new uint[193];
        internal static readonly byte[] Maxwell = new byte[295];
        internal static ReadOnlySpan<ushort> Index => Slots;

        static AmpereTable()
        {
            if (Load(ref Slots[0], Slots.Length, ref Metadata[0], Metadata.Length,
                     ref Maxwell[0], Maxwell.Length, InstEmit.Callbacks.Length) != 0)
                throw new InvalidOperationException("Incompatible shader dispatch tables.");
        }

        private static ushort Lookup(int op) => Slots[(uint)op < 4096 ? op : op & 511];

        public static InstOp GetOp(ulong address, ulong lo, ulong hi)
        {
            uint item = Metadata[Slots[(int)(lo & 4095)] & 255];
            return new InstOp(address, lo, hi, (InstName)(item & 255),
                InstEmit.Callbacks[item >> 24], (InstProps)((item >> 8) & 65535));
        }

        public static bool HasUniformGuard(int opcode) => (Lookup(opcode) & 256) != 0;
        public static bool ReadsConstantBank(AmpereOp x) => (Slots[x.Opcode] & 512) != 0;
        public static bool WritesRd(int opcode, bool uniform) => (Lookup(opcode) & (uniform ? 2048 : 1024)) != 0;
    }

    static partial class InstEmit
    {
        internal static readonly InstEmitter[] Callbacks = [
"#;

// Most unsupported instructions report the mnemonic. The following forms
// also report their operand encoding. Ram, Sam and the silent Votevtg
// handler stay intact in the pinned source.
const UNSUPPORTED: &str = r#"        private static void UnsupportedMaxwell(EmitterContext context)
        {
            string name = context.CurrOp.Row switch
            {
                61 => "FchkR",
                62 => "FchkI",
                63 => "FchkC",
                129 => "IdpR",
                130 => "IdpC",
                136 => "ImadspR",
                137 => "ImadspI",
                138 => "ImadspC",
                139 => "ImadspRc",
                _ => context.CurrOp.Name.ToString()
            };
            context.TranslatorContext.GpuAccessor.Log($"Shader instruction {name} is not implemented.");
        }

"#;

type Aliases = HashMap<String, String>;

fn validate(rows: &[&str], selectors: &[u8], aliases: &Aliases) -> Result<()> {
    ensure!(rows.len() == selectors.len(), "Unexpected shader row count");
    for (i, (&name, &id)) in rows.iter().zip(selectors).enumerate() {
        let mut root = name;
        // Ampere votes, for example, previously forwarded through a
        // Maxwell method which in turn forwarded to the replay reader.
        for _ in 0..aliases.len() {
            let Some(target) = aliases.get(root) else {
                break;
            };
            root = target;
        }
        ensure!(
            root == roots::CALLBACKS[id as usize].0,
            "Shader row {i} ({name}) resolved to unexpected routine {root}"
        );
    }
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let dir = shader.join("Instructions");
    let m = shader.join("Decoders/InstTable.cs");
    let a = dir.join("InstEmitAmpere.cs");
    let e = dir.join("InstEmit.cs");
    let maxwell = pinned(&m, MAXWELL)?;
    let ampere = fs::read_to_string(&a)?;
    let (header, tail) = ampere.split_at(
        ampere
            .find("    // An ALU source operand")
            .context("Missing Ampere source")?,
    );
    ensure!(
        hash(header.as_bytes()) == AMPERE_HEADER,
        "Unexpected Ampere dispatch header"
    );
    let diagnostic = pinned(&e, DIAGNOSTICS)?;
    let mx: Vec<_> = std::iter::once("null")
        .chain(
            maxwell
                .lines()
                .filter_map(|line| line.trim().strip_prefix("InstEmit.")?.strip_suffix(',')),
        )
        .collect();
    let amp: Vec<_> = header
        .lines()
        .filter_map(|line| {
            let method = line
                .trim()
                .strip_prefix("new(InstName.")?
                .split(", ")
                .nth(1)?;
            Some(method.strip_prefix("InstEmit.").unwrap_or(method))
        })
        .collect();

    let mut aliases = Aliases::new();
    let mut updates = Vec::new();
    let log = Regex::new(
        r#"(?m)^        public static void (\w+)\(EmitterContext context\)\n        \{\n            context\.TranslatorContext\.GpuAccessor\.Log\("Shader instruction (\w+) is not implemented\."\);\n        \}\n\n?"#,
    )?;
    for parts in log.captures_iter(&diagnostic) {
        ensure!(parts[1] == parts[2], "Unexpected Maxwell diagnostic");
        aliases.insert(parts[1].into(), "UnsupportedMaxwell".into());
    }
    ensure!(aliases.len() == 41, "Unexpected Maxwell diagnostic count");
    let retained = log.replace_all(&diagnostic, "");
    let (head, body) = retained
        .split_once("        public static void Ram")
        .context("Missing RAM")?;
    updates.push((
        e.clone(),
        format!("{head}{UNSUPPORTED}        public static void Ram{body}"),
    ));

    // Only remove unconditional forwarding of the same context and no
    // other arguments. Keep overloads and all calculations in place.
    let alias = Regex::new(
        r"^        (?:public|private|internal) static void (\w+)\(EmitterContext (\w+)\) => (\w+)\((\w+)\);$",
    )?;
    let mut amp_body = String::new();
    for entry in fs::read_dir(&dir)? {
        let file = entry?.path();
        if file == e
            || !file
                .file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.starts_with("InstEmit") && x.ends_with(".cs"))
        {
            continue;
        }
        let source = if file == a {
            tail.to_string()
        } else {
            fs::read_to_string(&file)?
        };
        let mut out = String::new();
        for line in source.split_inclusive('\n') {
            if let Some(parts) = alias.captures(line.trim_end())
                && parts[2] == parts[4]
                && (mx.contains(&&parts[1]) || amp.contains(&&parts[1]))
            {
                ensure!(
                    aliases.insert(parts[1].into(), parts[3].into()).is_none(),
                    "Duplicate shader emitter"
                );
            } else {
                out.push_str(line);
            }
        }
        if file == a {
            amp_body = out;
        } else if out != source {
            updates.push((file, out));
        }
    }
    validate(&mx, &roots::MAXWELL, &aliases)?;
    validate(&amp, &roots::AMPERE, &aliases)?;

    let (prefix, rest) = maxwell
        .split_once("        private static readonly InstEmitter[] Emitters = [")
        .context("Missing Maxwell emitters")?;
    let (_, rest) = rest
        .split_once("        ];\n\n")
        .context("Incomplete Maxwell emitters")?;
    let rest = rest
        .replace("new uint[Emitters.Length]", "new uint[295]")
        .replace(
            "Emitters[id]",
            "InstEmit.Callbacks[AmpereTable.Maxwell[id]]",
        );
    updates.push((m, format!("{prefix}{rest}")));
    let (prefix, _) = header
        .split_once("    // Ampere opcode")
        .context("Missing Ampere emitters")?;
    let mut out = format!("{prefix}{TABLE}");
    for (name, _, _) in roots::CALLBACKS {
        // EmitFlow also takes an optional branch label. Only the
        // unlabelled form is a callback, so bind its default here.
        let name = if *name == "EmitFlow" {
            "static c => EmitFlow(c)"
        } else {
            name
        };
        writeln!(out, "            {name},")?;
    }
    out.push_str("        ];\n    }\n\n");
    ensure!(!amp_body.is_empty(), "Missing Ampere body");
    out.push_str(&amp_body);
    updates.push((a, out));
    for (file, out) in updates {
        fs::write(file, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_callbacks_validate_forwarding_chains_and_reject_drift() -> Result<()> {
        let mut links = Aliases::from([
            ("AVote".into(), "Vote".into()),
            ("Vote".into(), "EmitLongMove".into()),
        ]);
        let rows = ["AVote", "Vote"];
        let vote = roots::MAXWELL[285];
        validate(&rows, &[vote, vote], &links)?;
        ensure!(validate(&rows, &[vote], &links).is_err());
        links.insert("Vote".into(), "AVote".into());
        ensure!(validate(&rows, &[vote, vote], &links).is_err());
        links.insert("Vote".into(), "EmitMove".into());
        ensure!(validate(&rows, &[vote, vote], &links).is_err());
        Ok(())
    }
}
