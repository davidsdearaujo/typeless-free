//! Embeds the inference workers when `ENGINE_DIR` points at their build output.
//! Without it (plain `cargo run`) the server looks for them next to itself.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ENGINE_DIR");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ext = if env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" { ".exe" } else { "" };
    let mut code = String::new();
    for (name, constant) in [("engine-stt", "ENGINE_STT"), ("engine-llm", "ENGINE_LLM")] {
        let value = match env::var("ENGINE_DIR") {
            Ok(dir) => {
                let src = PathBuf::from(dir).join(format!("{name}{ext}"));
                println!("cargo:rerun-if-changed={}", src.display());
                let dst = out.join(name);
                fs::copy(&src, &dst).unwrap_or_else(|e| panic!("{}: {e}", src.display()));
                format!("Some(include_bytes!({dst:?}))")
            }
            Err(_) => "None".into(),
        };
        code += &format!("pub const {constant}: Option<&[u8]> = {value};\n");
    }
    let stub = env::var("ENGINE_DIR").map(|dir| PathBuf::from(dir).join("vulkan_stub.dll"));
    let value = match stub {
        Ok(src) if ext == ".exe" => {
            println!("cargo:rerun-if-changed={}", src.display());
            let dst = out.join("vulkan_stub.dll");
            fs::copy(&src, &dst).unwrap_or_else(|e| panic!("{}: {e}", src.display()));
            format!("Some(include_bytes!({dst:?}))")
        }
        _ => "None".into(),
    };
    code += &format!("pub const VULKAN_STUB: Option<&[u8]> = {value};\n");
    fs::write(out.join("engines.rs"), code).unwrap();
}
