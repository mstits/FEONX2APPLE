//! Keep the original stage and code predicate. Only the SPIR-V instructions
//! emitted by the pinned translator cross the native boundary.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const FLOAT: &str = r#"    [DllImport("feo_ryu", EntryPoint = "feo_ryu_uses_float64")]
    private static extern int UsesFloat64Native(ref byte module, int bytes);

    static bool UsesFloat64(byte[] spirv)
    {
        return UsesFloat64Native(ref MemoryMarshal.GetArrayDataReference(spirv), spirv.Length) switch
        {
            0 => false,
            1 => true,
            _ => throw new InvalidOperationException("invalid SPIR-V instruction stream")
        };
    }

"#;

const COUNTER: &str = r#"        // Fifteen words of constants. The ballot replacement saves at least one.
        byte[] output = new byte[checked(spirv.Length + 14 * sizeof(uint))];
        int size = LowerCounter(ref MemoryMarshal.GetArrayDataReference(spirv), spirv.Length,
                                ref MemoryMarshal.GetArrayDataReference(output), output.Length);
        if (size < 0) throw new InvalidOperationException("visibility counter: " + (size switch
        {
            -2 => "SPIR-V shape changed",
            -3 => "ballot predicate changed",
            -4 => "lane id use changed",
            _ => "invalid SPIR-V instruction stream"
        }));
        if (size != output.Length) Array.Resize(ref output, size);
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/tools/dmsh_xlate/Program.cs");
    let mut source = crate::pinned(
        &path,
        "7cc4d1fcc26ad810b003e8718696f698e0d5a8953737838270444d4ab4bd7bf9",
    )?;
    let scan = source
        .find("    static bool UsesFloat64(")
        .context("Missing SPIR-V scan")?;
    let end = source
        .find("    static RayTracingProgram ReadRayTracingProgram(")
        .context("Missing ray-tracing descriptor")?;
    ensure!(scan < end, "Unexpected translator layout");
    source.replace_range(scan..end, FLOAT);

    let apply = source
        .find("    internal static byte[] Apply(")
        .context("Missing vertex lowering")?;
    let start = source
        .find("        uint[] w = new uint[spirv.Length / 4];")
        .context("Missing counter pass")?;
    let note = source
        .find("        notes.Add(\"visibility counter lowered")
        .context("Missing lowering result")?;
    let result = source
        .find("        byte[] output = new byte[result.Count * 4];")
        .context("Missing output copy")?;
    ensure!(
        apply < start && start < note && note < result,
        "Unexpected vertex lowering layout"
    );
    let end = result
        + source[result..]
            .find("return output;")
            .context("Missing SPIR-V output")?;
    source.replace_range(result..end, "        ");
    source.replace_range(start..note, COUNTER);
    source.insert_str(apply, r#"    [DllImport("feo_ryu", EntryPoint = "feo_ryu_lower_counter")]
    private static extern int LowerCounter(ref byte module, int bytes, ref byte output, int capacity);

"#);
    fs::write(path, source)?;
    Ok(())
}
