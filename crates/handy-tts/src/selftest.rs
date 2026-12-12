//! `vaakora-tts --self-test`: proves the ONNX Runtime this binary was built with initialises and
//! runs a graph, with no model, device or stdin.
//!
//! `selftest.onnx` is ONNX IR 8, opset 13: one `Identity` node from input `x` to output `y`, both
//! float32 of shape [1, 4], in a graph named `self-test`. No tool wrote it: it is the bytes
//! `tests::encode_graph` builds, and `fixture_matches_the_encoder` keeps the two equal. The
//! protobuf field numbers come from onnx.proto (onnx v1.17.0):
//!
//! - `ModelProto`: `ir_version` = 1, `graph` = 7, `opset_import` = 8
//! - `OperatorSetIdProto`: `domain` = 1 (left out, the default ONNX domain), `version` = 2
//! - `GraphProto`: `node` = 1, `name` = 2, `input` = 11, `output` = 12
//! - `NodeProto`: `input` = 1, `output` = 2, `op_type` = 4
//! - `ValueInfoProto`: `name` = 1, `type` = 2
//! - `TypeProto`: `tensor_type` = 1
//! - `TypeProto.Tensor`: `elem_type` = 1 (`FLOAT` = 1), `shape` = 2
//! - `TensorShapeProto`: `dim` = 1
//! - `TensorShapeProto.Dimension`: `dim_value` = 1

use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::path::Path;

const GRAPH: &[u8] = include_bytes!("selftest.onnx");
const INPUT: [f32; 4] = [1.0, 2.0, 3.0, 4.0];

/// Runs the built-in graph on the CPU through the session path the voices use and returns the
/// line to print. That path loads a graph from a file, so the graph is written to `dir` for the
/// length of the run and removed however the run ends.
pub fn run(dir: &Path) -> Result<String> {
    let path = dir.join(format!("vaakora-tts-self-test-{}.onnx", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .context("create the self-test graph")?;
    let _remove = RemoveOnDrop(&path);
    file.write_all(GRAPH).context("write the self-test graph")?;
    drop(file);
    check(&run_graph(&path)?)?;
    Ok(format!("self-test: ok onnxruntime {}", ort::info()))
}

/// Removes the file this process created when dropped: on success, on an error and on a panic.
struct RemoveOnDrop<'a>(&'a Path);
impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn run_graph(path: &Path) -> Result<Vec<f32>> {
    let lane = crate::cancellation::Cancellation::new()?;
    let mut session = crate::graph::session_for_lane(path, 1, &lane)?;
    let input = ort::value::Tensor::from_array(([1, 4], INPUT.to_vec()))?;
    let output = session.run_with_options(ort::inputs!["x" => input], &lane.options)?;
    Ok(output.at(0)?.try_extract_tensor::<f32>()?.1.to_vec())
}

/// An `Identity` graph must hand the input back unchanged.
fn check(output: &[f32]) -> Result<()> {
    ensure!(
        output == INPUT,
        "the self-test graph returned {output:?}, not {INPUT:?}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        for _ in 0..10 {
            let low = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(low);
                return;
            }
            out.push(low | 0x80);
        }
    }
    /// A varint field: wire type 0.
    fn int(field: u64, value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        varint(field << 3, &mut out);
        varint(value, &mut out);
        out
    }
    /// A length-delimited field (string or nested message): wire type 2.
    fn bytes(field: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(field << 3 | 2, &mut out);
        varint(payload.len() as u64, &mut out);
        out.extend_from_slice(payload);
        out
    }
    /// A `ValueInfoProto` for a float32 tensor of shape [1, 4].
    fn float_1x4(name: &str) -> Vec<u8> {
        let shape = [bytes(1, &int(1, 1)), bytes(1, &int(1, 4))].concat();
        let tensor = [int(1, 1), bytes(2, &shape)].concat();
        [bytes(1, name.as_bytes()), bytes(2, &bytes(1, &tensor))].concat()
    }
    fn encode_graph() -> Vec<u8> {
        let node = [bytes(1, b"x"), bytes(2, b"y"), bytes(4, b"Identity")].concat();
        let graph = [
            bytes(1, &node),
            bytes(2, b"self-test"),
            bytes(11, &float_1x4("x")),
            bytes(12, &float_1x4("y")),
        ]
        .concat();
        [int(1, 8), bytes(7, &graph), bytes(8, &int(2, 13))].concat()
    }

    /// Guards the committed fixture: it is exactly the documented graph, byte for byte.
    #[test]
    fn fixture_matches_the_encoder() {
        assert_eq!(GRAPH, encode_graph());
    }

    /// Guards the removal on a failing path: a panic while the guard is alive removes the file.
    #[test]
    fn a_panic_removes_the_guarded_file() {
        let scratch = std::path::PathBuf::from(std::env::var_os("HANDY_TTS_TEST_SCRATCH").unwrap());
        std::fs::create_dir_all(&scratch).unwrap();
        let path = scratch.join(format!("selftest-guard-{}.onnx", std::process::id()));
        std::fs::write(&path, GRAPH).unwrap();
        let unwound = std::panic::catch_unwind(|| {
            let _remove = RemoveOnDrop(&path);
            panic!("the run failed");
        });
        assert!(unwound.is_err());
        assert!(!path.exists(), "the guarded file outlived the panic");
    }

    /// Guards the output comparison: only the input values, in order, pass.
    #[test]
    fn only_the_input_values_pass() {
        check(&INPUT).unwrap();
        assert!(check(&[1.0, 2.0, 3.0, 5.0]).is_err());
        assert!(check(&[1.0, 2.0, 3.0]).is_err());
        assert!(check(&[]).is_err());
    }
}
