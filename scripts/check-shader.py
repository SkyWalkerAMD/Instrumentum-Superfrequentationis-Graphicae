#!/usr/bin/env python3
"""Verify cleanroom integrity and reproducibility of the compute worker shader."""

import argparse
import hashlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path


SHADER_REL_DIR = Path("crates") / "isg-compute-worker" / "shaders"
PINNED_COMP_SIZE = 636
PINNED_COMP_SHA256 = "5bd743cb630d54d5e06cb3564c567928e28fb92f002d7d4da3a11817274f1bd0"
PINNED_SPV_SIZE = 1776
PINNED_SPV_SHA256 = "a143ea2e63ad581ea573231e4631ea00693719d2f2366bdf0b5e234f604d4069"
PINNED_GLSLANG_VERSION = "15.1.0"

SPIRV_MAGIC = 0x07230203
EXPECTED_MIX_CONSTANT = 0x85EBCA6B

# SPIR-V opcodes that carry source paths, symbol names, or debug annotations.
DEBUG_OPCODES = {
    2: "OpSourceContinued",
    3: "OpSource",
    4: "OpSourceExtension",
    5: "OpName",
    6: "OpMemberName",
    7: "OpString",
    8: "OpLine",
    317: "OpNoLine",
    330: "OpModuleProcessed",
}

OP_EXT_INST_IMPORT = 11
OP_ENTRY_POINT = 15
OP_EXECUTION_MODE = 16
OP_CONSTANT = 43
OP_DECORATE = 71

EXEC_MODEL_GL_COMPUTE = 5
EXEC_MODE_LOCAL_SIZE = 17
DEC_NON_WRITABLE = 24
DEC_NON_READABLE = 25
DEC_BINDING = 33
DEC_DESCRIPTOR_SET = 34


def decode_spirv_string(words):
    raw = struct.pack("<{}I".format(len(words)), *words)
    nul = raw.find(b"\x00")
    if nul == -1:
        raise ValueError("unterminated SPIR-V literal string")
    return raw[:nul].decode("utf-8", errors="strict")


def inspect_spirv(data, label="stress.spv"):
    """Validate SPIR-V header, word stream, zero debug opcodes, and shader structure."""
    if len(data) < 20:
        raise ValueError("{}: SPIR-V binary too small ({} bytes)".format(label, len(data)))
    if len(data) % 4 != 0:
        raise ValueError("{}: SPIR-V size {} is not 4-byte aligned".format(label, len(data)))

    word_count_total = len(data) // 4
    words = struct.unpack("<{}I".format(word_count_total), data)
    magic, version, _, bound, schema = words[:5]
    if magic != SPIRV_MAGIC:
        raise ValueError("{}: invalid SPIR-V magic 0x{:08x} (expected 0x{:08x})".format(
            label, magic, SPIRV_MAGIC))
    if (version & 0xFF0000FF) != 0 or version < 0x00010000:
        raise ValueError("{}: invalid SPIR-V version 0x{:08x}".format(label, version))
    if bound == 0:
        raise ValueError("{}: SPIR-V ID bound must be nonzero".format(label))
    if schema != 0:
        raise ValueError("{}: unsupported SPIR-V schema {}".format(label, schema))

    found_debug = []
    ext_imports = set()
    entry_points = []
    local_sizes = {}
    decorations = {}
    constants = set()

    offset = 5
    while offset < word_count_total:
        header = words[offset]
        wc = header >> 16
        opcode = header & 0xFFFF
        if wc < 1 or offset + wc > word_count_total:
            raise ValueError("{}: truncated instruction at word {} (wc={}, op={})".format(
                label, offset, wc, opcode))
        operands = words[offset + 1:offset + wc]

        if opcode in DEBUG_OPCODES:
            found_debug.append("{}({})".format(DEBUG_OPCODES[opcode], opcode))
        elif opcode == OP_EXT_INST_IMPORT and len(operands) >= 2:
            ext_imports.add(decode_spirv_string(operands[1:]))
        elif opcode == OP_ENTRY_POINT and len(operands) >= 3:
            entry_points.append((operands[0], operands[1], decode_spirv_string(operands[2:])))
        elif opcode == OP_EXECUTION_MODE and len(operands) >= 5:
            if operands[1] == EXEC_MODE_LOCAL_SIZE:
                local_sizes[operands[0]] = (operands[2], operands[3], operands[4])
        elif opcode == OP_DECORATE and len(operands) >= 2:
            target = operands[0]
            dec = operands[1]
            dec_args = operands[2:]
            decorations.setdefault(target, []).append((dec, dec_args))
        elif opcode == OP_CONSTANT and len(operands) == 3:
            constants.add(operands[2])

        offset += wc

    errors = []
    if found_debug:
        errors.append("forbidden SPIR-V debug opcodes present: {}".format(", ".join(found_debug)))
    if "GLSL.std.450" not in ext_imports:
        errors.append("missing GLSL.std.450 OpExtInstImport")
    if len(entry_points) != 1:
        errors.append("expected exactly 1 entry point, got {}".format(len(entry_points)))
    else:
        exec_model, fn_id, fn_name = entry_points[0]
        if exec_model != EXEC_MODEL_GL_COMPUTE or fn_name != "main":
            errors.append("unexpected entry point model={} name={!r}".format(exec_model, fn_name))
        if local_sizes.get(fn_id) != (64, 1, 1):
            errors.append("expected LocalSize (64, 1, 1), got {!r}".format(local_sizes.get(fn_id)))

    found_bindings = {}
    for target, dec_list in decorations.items():
        dec_map = {}
        for dec, dec_args in dec_list:
            dec_map[dec] = dec_args
        if DEC_DESCRIPTOR_SET in dec_map and DEC_BINDING in dec_map:
            dset = dec_map[DEC_DESCRIPTOR_SET]
            binding = dec_map[DEC_BINDING]
            if dset == (0,) and len(binding) == 1:
                found_bindings[binding[0]] = set(dec_map.keys())
    if 0 not in found_bindings or DEC_NON_WRITABLE not in found_bindings[0]:
        errors.append("missing readonly storage buffer at set=0 binding=0")
    if 1 not in found_bindings or DEC_NON_READABLE not in found_bindings[1]:
        errors.append("missing writeonly storage buffer at set=0 binding=1")
    if EXPECTED_MIX_CONSTANT not in constants:
        errors.append("missing expected shader constant 0x{:08x}".format(EXPECTED_MIX_CONSTANT))

    if errors:
        raise ValueError("{}: {}".format(label, "; ".join(errors)))


def is_pinned_glslang_version(version_output):
    pattern = r"(?:^|[^0-9])" + re.escape(PINNED_GLSLANG_VERSION) + r"(?:[^0-9]|$)"
    return re.search(pattern, version_output) is not None


def run_tool(args):
    return subprocess.run(
        [str(item) for item in args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
    )


def verify_shader(repo_dir, require_compiler=False):
    shader_dir = Path(repo_dir) / SHADER_REL_DIR
    comp_path = shader_dir / "stress.comp"
    spv_path = shader_dir / "stress.spv"

    if not comp_path.is_file():
        raise ValueError("missing shader source: {}".format(comp_path))
    if not spv_path.is_file():
        raise ValueError("missing compiled shader: {}".format(spv_path))

    comp_bytes = comp_path.read_bytes()
    spv_bytes = spv_path.read_bytes()

    tier1_errors = []
    try:
        inspect_spirv(spv_bytes, label=spv_path.name)
    except ValueError as exc:
        tier1_errors.append(str(exc))

    comp_sha = hashlib.sha256(comp_bytes).hexdigest()
    spv_sha = hashlib.sha256(spv_bytes).hexdigest()
    if len(comp_bytes) != PINNED_COMP_SIZE or comp_sha != PINNED_COMP_SHA256:
        tier1_errors.append(
            "stress.comp digest/size mismatch (got {} bytes {}, expected {} bytes {})".format(
                len(comp_bytes), comp_sha, PINNED_COMP_SIZE, PINNED_COMP_SHA256))
    if len(spv_bytes) != PINNED_SPV_SIZE or spv_sha != PINNED_SPV_SHA256:
        tier1_errors.append(
            "stress.spv digest/size mismatch (got {} bytes {}, expected {} bytes {})".format(
                len(spv_bytes), spv_sha, PINNED_SPV_SIZE, PINNED_SPV_SHA256))

    if tier1_errors:
        raise ValueError("; ".join(tier1_errors))

    spirv_val = shutil.which("spirv-val")
    glslang = shutil.which("glslangValidator")

    if require_compiler:
        missing = []
        if not spirv_val:
            missing.append("spirv-val")
        if not glslang:
            missing.append("glslangValidator")
        if missing:
            raise ValueError("--require-compiler set but missing tools in PATH: {}".format(
                ", ".join(missing)))

    notes = ["tier1=ok"]

    if spirv_val:
        val_res = run_tool([spirv_val, "--target-env", "vulkan1.1", spv_path])
        if val_res.returncode != 0:
            raise ValueError("spirv-val rejected checked-in stress.spv: {}".format(
                (val_res.stderr or val_res.stdout).strip()))
        notes.append("spirv-val(checked-in)=ok")

    if glslang:
        ver_res = run_tool([glslang, "--version"])
        ver_text = (ver_res.stdout or "") + "\n" + (ver_res.stderr or "")
        exact_version = is_pinned_glslang_version(ver_text)

        with tempfile.TemporaryDirectory(prefix="isg-shader-check-") as tmp:
            rebuilt = Path(tmp) / "stress.spv"
            compile_res = run_tool([
                glslang,
                "-V",
                "-g0",
                "--target-env",
                "vulkan1.1",
                "-S",
                "comp",
                "-o",
                rebuilt,
                comp_path,
            ])
            if compile_res.returncode != 0:
                raise ValueError("glslangValidator failed to compile stress.comp: {}".format(
                    (compile_res.stderr or compile_res.stdout).strip()))
            rebuilt_bytes = rebuilt.read_bytes()
            inspect_spirv(rebuilt_bytes, label="recompiled stress.spv")
            if spirv_val:
                rebuilt_val = run_tool([spirv_val, "--target-env", "vulkan1.1", rebuilt])
                if rebuilt_val.returncode != 0:
                    raise ValueError("spirv-val rejected recompiled stress.spv: {}".format(
                        (rebuilt_val.stderr or rebuilt_val.stdout).strip()))
            if exact_version:
                if rebuilt_bytes != spv_bytes:
                    raise ValueError(
                        "glslangValidator {} recompile differs from checked-in stress.spv".format(
                            PINNED_GLSLANG_VERSION))
                notes.append("glslangValidator({})=byte-exact".format(PINNED_GLSLANG_VERSION))
            else:
                notes.append("glslangValidator(non-15.1.0)=validated")

    return notes


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository root containing crates/isg-compute-worker/shaders/",
    )
    parser.add_argument(
        "--require-compiler",
        action="store_true",
        help="fail if spirv-val or glslangValidator is not installed in PATH",
    )
    args = parser.parse_args(argv)

    try:
        notes = verify_shader(args.repo, require_compiler=args.require_compiler)
    except (OSError, ValueError) as exc:
        sys.exit("Shader check: {}".format(exc))
    print("Shader cleanroom check passed ({})".format(", ".join(notes)))


if __name__ == "__main__":
    main()
