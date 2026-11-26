//! Prints an ONNX model's inputs, outputs and custom metadata (adapter bring-up aid).
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let env = ort::init().with_telemetry(false).build()?;
    for path in std::env::args().skip(1) {
        let s = ort::session::Session::builder(&env)?.commit_from_file(&path)?;
        println!("== {path}");
        for i in s.inputs() {
            println!("  in  {} {:?}", i.name(), i.dtype());
        }
        for o in s.outputs() {
            println!("  out {} {:?}", o.name(), o.dtype());
        }
        let m = s.metadata()?;
        for k in m.custom_keys()? {
            println!("  meta {k} = {:?}", m.custom(&k));
        }
    }
    Ok(())
}
