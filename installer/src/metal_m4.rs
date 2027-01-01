//! Pipeline archive, compilation, render pipeline state and warmup.
//! The adapters share entry points in the renderer's translation unit.
#[path = "metal_m4_captures.rs"]
mod captures;
#[path = "metal_m4_compiler.rs"]
mod compiler;
#[path = "metal_m4_index.rs"]
mod index;
#[path = "metal_m4_pso.rs"]
mod pso;
#[path = "metal_m4_warmup.rs"]
mod warmup;

pub(super) fn apply(source: &mut String) -> anyhow::Result<()> {
    for adapter in [
        index::apply,
        captures::apply,
        compiler::apply,
        pso::apply,
        warmup::apply,
    ] {
        *source = adapter(source).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}
