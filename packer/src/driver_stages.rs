//! Execute one batch of Mac build operations up to the next observation.
//! The installed driver owns the open packages and callable profile hooks.
//! Every invocation carries its own observations, including nested builds.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Begin,
    Heap,
    Modules,
    Capture,
    Archives,
    Shaders,
    Gl,
    GlRetry,
    Split,
    Finish,
    Publish,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Output {
    App,
    Run,
    AppChild,
    RunChild,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shader {
    None,
    Gl,
    Vk,
    Seed,
    Split,
}

// The original pipeline plan supplies the static policy. Never recalculate
// ownership from a profile that a later split callback may have replaced.
#[derive(Deserialize)]
struct Plan {
    output: Output,
    shader: Shader,
    own: bool,
    heap: bool,
    regions: bool,
    probe_gl: bool,
    probe_ue: bool,
    retry_gl: bool,
    decoder: bool,
    discover: bool,
    siblings: bool,
    runtime: bool,
}

#[derive(Deserialize)]
struct Inputs {
    seed: bool,
    resplit: bool,
    output_file: bool,
    patches: bool,
    glslc: bool,
    glcap: bool,
    vkcap: bool,
    uedec: bool,
    dlc: bool,
    seen: bool,
    nvn: bool,
    raw_input: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Observations {
    rom: bool,
    region: bool,
    hybrid: bool,
    wanted: bool,
    dlc_ue: bool,
    captured: bool,
    failed: bool,
    retry: bool,
    mapped: bool,
    observed: bool,
    decoder: bool,
    programs: bool,
}

#[derive(Deserialize)]
pub(crate) struct Step {
    phase: Phase,
    plan: Plan,
    inputs: Inputs,
    facts: Observations,
}

impl Step {
    pub(crate) fn advance(self) -> Result<Value> {
        Ok(serde_json::to_value(self.schedule())?)
    }

    fn schedule(self) -> (Option<Phase>, Vec<&'static str>) {
        use Phase::*;
        let Self {
            phase,
            plan: p,
            inputs: i,
            facts: f,
        } = self;
        let parent = matches!(p.output, Output::App | Output::Run);
        let mut ops = Vec::new();
        let next = match phase {
            Begin => {
                ops.push("metadata");
                if !i.output_file && matches!(p.output, Output::App | Output::AppChild) {
                    ops.push("default_output");
                }
                if p.output == Output::App {
                    ops.push("kept_icon");
                }
                ops.push("cleanable");
                if p.output == Output::App {
                    ops.push("announce");
                }
                ops.extend(["languages", "rewrite", "chain"]);
                if p.own {
                    ops.push("prepare");
                }
                Some(Heap)
            }
            Heap => {
                if p.own && p.heap && f.rom {
                    ops.push("heap");
                }
                // The heap callback may change the profile or source.
                ops.push("rom");
                Some(Modules)
            }
            Modules => {
                if f.rom || !i.seed {
                    ops.push("capture_nro");
                }
                if i.patches && parent {
                    ops.push("check_single");
                }
                ops.push("nro_env");
                if f.rom && p.regions {
                    ops.push("probe_region");
                }
                Some(Capture)
            }
            Capture => {
                if f.region {
                    ops.push("region");
                }
                if i.glslc {
                    ops.push("glslc");
                }
                if p.probe_gl {
                    ops.push("probe_gl");
                }
                Some(Archives)
            }
            Archives => {
                if p.probe_gl && f.hybrid {
                    ops.push("add_hybrid");
                }
                if p.probe_ue {
                    ops.push("probe_ue");
                }
                Some(Shaders)
            }
            Shaders => {
                if f.dlc_ue {
                    ops.push("add_ue");
                }
                if i.uedec || f.dlc_ue {
                    ops.push("decode_ue");
                }
                ops.push("overlays");
                match p.shader {
                    Shader::None => {
                        ops.push("shaderless");
                        Some(Finish)
                    }
                    Shader::Gl | Shader::Vk => {
                        let gl = matches!(p.shader, Shader::Gl);
                        let capture = if gl { i.glcap } else { i.vkcap };
                        if capture {
                            ops.push("capture_layer");
                        } else if i.seed {
                            ops.push("seed_layer");
                        }
                        if gl {
                            ops.push("gl_inputs");
                            Some(Gl)
                        } else {
                            ops.push("vk");
                            Some(Finish)
                        }
                    }
                    Shader::Seed => {
                        ops.push("seed");
                        Some(Finish)
                    }
                    Shader::Split => {
                        if i.resplit {
                            ops.push("clear_seed");
                        }
                        if !p.decoder && i.dlc {
                            ops.push("dlc_decoder");
                        }
                        if !p.own {
                            ops.push("mapped");
                        }
                        Some(Split)
                    }
                }
            }
            Gl => {
                if p.retry_gl && !f.captured && f.rom {
                    ops.push("try_gl");
                    Some(GlRetry)
                } else {
                    ops.push("gl");
                    Some(Finish)
                }
            }
            GlRetry => {
                // At most one retry. A retry failure must leave the build
                // immediately, even if the new capture was empty.
                if f.retry {
                    ops.push(if f.failed {
                        "offline_failed"
                    } else {
                        "only_main"
                    });
                    ops.extend(["add_capture", "capture_layer", "retry_gl"]);
                } else if f.failed {
                    ops.push("raise_gl");
                    return (None, ops);
                }
                Some(Finish)
            }
            Split => {
                if p.decoder || f.decoder {
                    ops.push("decoder");
                }
                if !p.own && !f.mapped {
                    ops.push("working_profile");
                }
                if !p.own && f.mapped {
                    ops.push("derive_hooks");
                }
                ops.push("split");
                if f.observed {
                    ops.push("coverage");
                }
                if i.seen {
                    ops.push("seen");
                }
                ops.push("build");
                if f.hybrid {
                    ops.push("capture_hybrid");
                    if p.own && !f.wanted {
                        ops.push("record");
                    }
                    ops.push("translate_hybrid");
                }
                Some(Finish)
            }
            Finish => {
                ops.push("environment");
                if i.nvn && f.decoder {
                    ops.push("overlay_hook");
                }
                ops.push("romfs");
                if p.discover {
                    ops.push("check_programs");
                }
                Some(Publish)
            }
            Publish => {
                if p.discover && !f.programs {
                    ops.push("discover");
                }
                if p.runtime {
                    ops.push("runtime");
                }
                if parent {
                    if p.siblings {
                        ops.push("siblings");
                    }
                    if i.patches {
                        ops.push("check_siblings");
                    }
                    ops.extend(["finalize", "host"]);
                }
                match p.output {
                    Output::AppChild => ops.extend(["cleanup", "persist_child", "app_child"]),
                    Output::RunChild => ops.extend(["cleanup", "persist_child", "run_child"]),
                    Output::App => {
                        ops.push("app");
                        if i.raw_input {
                            ops.push("save");
                        }
                        ops.extend(["cleanup", "persist", "app_done"]);
                    }
                    Output::Run => {
                        ops.extend(["run", "cleanup", "child_commands", "persist", "run_done"]);
                    }
                }
                None
            }
        };
        (next, ops)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(phase: Phase, mask: u16) -> Step {
        let bit = |n: u32| mask & (1u16 << n) != 0;
        Step {
            phase,
            plan: Plan {
                output: match mask & 3 {
                    0 => Output::App,
                    1 => Output::Run,
                    2 => Output::AppChild,
                    _ => Output::RunChild,
                },
                shader: Shader::Split,
                own: bit(2),
                heap: false,
                regions: false,
                probe_gl: false,
                probe_ue: false,
                retry_gl: bit(2),
                decoder: bit(3),
                discover: bit(4),
                siblings: bit(5),
                runtime: bit(6),
            },
            inputs: Inputs {
                seed: false,
                resplit: false,
                output_file: false,
                patches: bit(3),
                glslc: false,
                glcap: false,
                vkcap: false,
                uedec: false,
                dlc: false,
                seen: bit(4),
                nvn: true,
                raw_input: bit(7),
            },
            facts: Observations {
                captured: bit(3),
                rom: bit(4),
                failed: bit(5),
                retry: bit(6),
                hybrid: bit(5),
                wanted: bit(6),
                mapped: bit(7),
                observed: bit(8),
                ..Observations::default()
            },
        }
    }

    #[test]
    fn profile_hooks_and_coverage_follow_ownership() {
        for mask in 0..512 {
            let (next, actions) = step(Phase::Split, mask).schedule();
            assert!(matches!(next, Some(Phase::Finish)));
            assert_eq!(actions.contains(&"working_profile"), mask & 132 == 0);
            assert_eq!(actions.contains(&"derive_hooks"), mask & 132 == 128);
            assert_eq!(actions.contains(&"record"), mask & 100 == 36);
            assert_eq!(actions.contains(&"coverage"), mask & 256 != 0);
            assert!(actions.contains(&"split") && actions.contains(&"build"));
        }
    }

    #[test]
    fn gl_retries_once_or_returns_the_first_failure() {
        for mask in 0..128 {
            let (next, actions) = step(Phase::Gl, mask).schedule();
            assert_eq!(matches!(next, Some(Phase::GlRetry)), mask & 28 == 20);
            assert_eq!(actions.len(), 1);
            let (next, actions) = step(Phase::GlRetry, mask).schedule();
            assert_eq!(next.is_none(), mask & 96 == 32);
            assert!(!matches!(next, Some(Phase::Gl | Phase::GlRetry)));
            assert_eq!(actions.contains(&"raise_gl"), mask & 96 == 32);
            assert_eq!(actions.contains(&"retry_gl"), mask & 64 != 0);
        }
    }

    #[test]
    fn sibling_artifacts_precede_publication() {
        for mask in 0..256 {
            let (next, actions) = step(Phase::Publish, mask).schedule();
            assert!(next.is_none());
            assert_eq!(actions.contains(&"host"), mask & 2 == 0);
            assert_eq!(actions.contains(&"save"), mask & 131 == 128);
            assert_eq!(actions.contains(&"siblings"), mask & 34 == 32);
            assert_eq!(actions.iter().filter(|&&op| op == "cleanup").count(), 1);
            let tail = &actions[actions.len() - 3..];
            match mask & 3 {
                0 => assert_eq!(tail, ["cleanup", "persist", "app_done"]),
                1 => assert_eq!(tail, ["child_commands", "persist", "run_done"]),
                2 => assert_eq!(tail, ["cleanup", "persist_child", "app_child"]),
                _ => assert_eq!(tail, ["cleanup", "persist_child", "run_child"]),
            }
        }
    }
}
