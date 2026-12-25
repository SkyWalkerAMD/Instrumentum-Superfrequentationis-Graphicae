#!/usr/bin/env python3
"""Mutation test suite for scripts/check-shader.py."""

import importlib.util
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
CHECKER = REPO_ROOT / "scripts" / "check-shader.py"
SHADER_REL = Path("crates") / "isg-compute-worker" / "shaders"


def load_checker_module():
    spec = importlib.util.spec_from_file_location("check_shader_mod", str(CHECKER))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def copy_shader_repo(tmp_dir):
    dst_repo = Path(tmp_dir) / "repo"
    dst_shaders = dst_repo / SHADER_REL
    dst_shaders.mkdir(parents=True)
    for name in ("stress.comp", "stress.spv"):
        shutil.copy2(str(REPO_ROOT / SHADER_REL / name), str(dst_shaders / name))
    return dst_repo, dst_shaders


def run_checker(repo_dir, extra_args=(), env=None):
    cmd = [sys.executable, "-B", str(CHECKER), "--repo", str(repo_dir)]
    cmd.extend(extra_args)
    return subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
        env=env,
    )


def inject_spirv_instruction(spv_bytes, opcode, payload_words=()):
    """Insert a single SPIR-V instruction immediately after the 5-word header."""
    wc = 1 + len(payload_words)
    inst = struct.pack("<{}I".format(wc), (wc << 16) | opcode, *payload_words)
    return spv_bytes[:20] + inst + spv_bytes[20:]


class CheckShaderTest(unittest.TestCase):
    def assert_cli_fails(self, repo_dir, expected_fragment, extra_args=(), env=None):
        res = run_checker(repo_dir, extra_args=extra_args, env=env)
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        self.assertNotEqual(res.returncode, 0, "expected failure, got pass:\n" + combined)
        self.assertIn(expected_fragment, combined)

    def test_intact_repo_shaders_pass(self):
        res = run_checker(REPO_ROOT)
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertIn("tier1=ok", res.stdout)

    def test_modified_stress_comp_constant_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, shaders = copy_shader_repo(tmp)
            comp = shaders / "stress.comp"
            text = comp.read_text(encoding="utf-8")
            self.assertIn("0x85ebca6bu", text)
            comp.write_text(text.replace("0x85ebca6bu", "0x85ebca6cu", 1), encoding="utf-8")
            self.assert_cli_fails(repo, "stress.comp digest/size mismatch")

    def test_flipped_byte_in_stress_spv_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, shaders = copy_shader_repo(tmp)
            spv = shaders / "stress.spv"
            data = bytearray(spv.read_bytes())
            data[-1] ^= 0x01
            spv.write_bytes(bytes(data))
            self.assert_cli_fails(repo, "stress.spv digest/size mismatch")

    def test_invalid_spirv_magic_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, shaders = copy_shader_repo(tmp)
            spv = shaders / "stress.spv"
            data = bytearray(spv.read_bytes())
            data[0] ^= 0xFF
            spv.write_bytes(bytes(data))
            self.assert_cli_fails(repo, "invalid SPIR-V magic")

    def test_unaligned_spirv_size_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, shaders = copy_shader_repo(tmp)
            spv = shaders / "stress.spv"
            spv.write_bytes(spv.read_bytes() + b"\x00")
            self.assert_cli_fails(repo, "not 4-byte aligned")

    def test_debug_opcode_injection_fails_all_forbidden_opcodes(self):
        mod = load_checker_module()
        intact = (REPO_ROOT / SHADER_REL / "stress.spv").read_bytes()
        mod.inspect_spirv(intact, label="intact")

        for opcode, name in mod.DEBUG_OPCODES.items():
            # Include dummy payload words for opcodes that normally take operands.
            payload = (1, 0) if opcode != 317 else ()
            mutated = inject_spirv_instruction(intact, opcode, payload)
            with self.assertRaises(ValueError) as ctx:
                mod.inspect_spirv(mutated, label="mutated")
            self.assertIn(name, str(ctx.exception))

        # Also verify end-to-end CLI surfaces debug opcode rejection on OpName / OpSource.
        for opcode, name in ((5, "OpName"), (3, "OpSource")):
            with tempfile.TemporaryDirectory() as tmp:
                repo, shaders = copy_shader_repo(tmp)
                spv = shaders / "stress.spv"
                spv.write_bytes(inject_spirv_instruction(spv.read_bytes(), opcode, (1, 0)))
                self.assert_cli_fails(repo, name)

    def test_missing_mix_constant_in_spirv_fails_structural_check(self):
        mod = load_checker_module()
        intact = (REPO_ROOT / SHADER_REL / "stress.spv").read_bytes()
        old_word = struct.pack("<I", 0x85EBCA6B)
        new_word = struct.pack("<I", 0x85EBCA6C)
        self.assertIn(old_word, intact)
        mutated = intact.replace(old_word, new_word, 1)
        with self.assertRaises(ValueError) as ctx:
            mod.inspect_spirv(mutated, label="mutated")
        self.assertIn("0x85ebca6b", str(ctx.exception))

    def test_pinned_glslang_version_matching(self):
        mod = load_checker_module()
        self.assertTrue(mod.is_pinned_glslang_version("Glslang Version: 11:15.1.0\nESSL Version: ..."))
        self.assertTrue(mod.is_pinned_glslang_version("15.1.0"))
        self.assertFalse(mod.is_pinned_glslang_version("Glslang Version: 11:14.0.0\n"))
        self.assertFalse(mod.is_pinned_glslang_version("Glslang Version: 11:15.1.00\n"))
        self.assertFalse(mod.is_pinned_glslang_version("Glslang Version: 11:15.1.1\n"))

    def test_require_compiler_fails_when_tools_absent(self):
        with tempfile.TemporaryDirectory() as empty_path_dir:
            env = dict(os.environ)
            env["PATH"] = empty_path_dir
            self.assert_cli_fails(
                REPO_ROOT,
                "missing tools in PATH",
                extra_args=("--require-compiler",),
                env=env,
            )


if __name__ == "__main__":
    unittest.main()
