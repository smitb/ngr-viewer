//! Compiles the WGSL shaders to SPIR-V, so no external shader compiler is needed.
use naga::{back::spv, front::wgsl, valid};
use std::{env, error::Error, fs, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    for name in ["dome", "overlay"] {
        let path = format!("shaders/{name}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let source = fs::read_to_string(&path)?;
        let module = wgsl::parse_str(&source).map_err(|e| e.emit_to_string(&source))?;
        let info =
            valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::IMMEDIATES).validate(&module)?;
        // The default options flip Y for us, so the shaders can use Y-up clip space.
        let words = spv::write_vec(&module, &info, &spv::Options::default(), None)?;
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        fs::write(Path::new(&env::var("OUT_DIR")?).join(format!("{name}.spv")), bytes)?;
    }
    Ok(())
}
