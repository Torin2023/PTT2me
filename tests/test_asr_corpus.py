"""No recordings, network, models or Apple audio tools are used by these tests."""
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import wave

spec = importlib.util.spec_from_file_location(
    "fleurs_corpus", Path(__file__).resolve().parents[1] / "scripts/prepare-fleurs-corpus.py")
corpus = importlib.util.module_from_spec(spec)
spec.loader.exec_module(corpus)

runtime_spec = importlib.util.spec_from_file_location(
    "runtime_corpus", Path(__file__).resolve().parents[1] / "scripts/make-runtime-corpus.py")
runtime_corpus = importlib.util.module_from_spec(runtime_spec)
runtime_spec.loader.exec_module(runtime_corpus)


class RuntimeCorpusTests(unittest.TestCase):
    def test_fixed_workload_matches_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "corpus"
            runtime_corpus.generate(output)
            entries = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(len(entries), 4)
            self.assertEqual(len({case["id"] for case in entries}), 4)
            self.assertEqual(sum(case["frames"] for case in entries), 162294)
            for case in entries:
                path = output / case["wav"]
                self.assertEqual(case["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
                with wave.open(str(path)) as wav:
                    self.assertEqual(wav.getparams()[:4], (1, 2, 16000, case["frames"]))
                    self.assertEqual(wav.getnframes() / 16000, case["duration_seconds"])

    def test_generator_rejects_existing_and_in_tree_destinations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.assertRaises(FileExistsError):
                runtime_corpus.generate(root)
            (root / ".git").mkdir()
            with self.assertRaises(ValueError):
                runtime_corpus.generate(root / "corpus")
            self.assertFalse((root / "corpus").exists())


def row(identifier, filename, frames):
    return f"{identifier}\t{filename}.wav\tfixture text\tfixture text\tunused\t{frames}\tunused\n"


class CorpusSelectionTests(unittest.TestCase):
    def test_selection_uses_first_eligible_recording_per_distinct_sentence(self):
        data = row(0, 1, 15999) + row(0, 2, 16000) + row(0, 3, 32000)
        data += row(1, 4, 400001) + row(1, 5, 400000)
        data += "".join(row(i, 100+i, 16000) for i in range(2, 30))
        selected = corpus.select_rows(data)
        self.assertEqual(len(selected), 16)
        self.assertEqual(list(selected)[:2], ["2.wav", "5.wav"])
        self.assertEqual([v["sentence_id"] for v in selected.values()], list(map(str, range(16))))

    def test_short_or_malformed_inputs_fail(self):
        for data in [row(1, 1, 16000), "1\t../secret.wav\tx\tx\tx\t16000\tx\n", "wrong schema"]:
            with self.assertRaises(ValueError):
                corpus.select_rows(data)

    def test_verification_rejects_changed_or_symlinked_inputs(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "input"
            path.write_bytes(b"public fixture")
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            with corpus.verified_input(path, digest, 100) as snapshot:
                self.assertEqual(snapshot.read(), b"public fixture")
            alias = Path(directory) / "alias"
            alias.symlink_to(path)
            with self.assertRaises((ValueError, OSError)):
                with corpus.verified_input(alias, digest, 100):
                    self.fail("symlink accepted")
            path.write_bytes(b"changed")
            with self.assertRaises(ValueError):
                with corpus.verified_input(path, digest, 100):
                    self.fail("changed input accepted")

    def test_verified_snapshot_survives_source_replacement_and_rewrite(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "input"
            original = b"pinned contents"
            path.write_bytes(original)
            digest = hashlib.sha256(original).hexdigest()
            with corpus.verified_input(path, digest, 100) as snapshot:
                path.write_bytes(b"concurrent rewrite")
                path.unlink()
                path.write_bytes(b"replacement inode")
                self.assertEqual(snapshot.read(), original)

    def test_snapshot_size_bound_precedes_processing(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "input"
            path.write_bytes(b"oversize")
            with self.assertRaises(ValueError):
                with corpus.verified_input(path, hashlib.sha256(b"oversize").hexdigest(), 3):
                    self.fail("oversized input accepted")

    def test_bad_archive_never_creates_output(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "input"
            path.write_bytes(b"not pinned archive")
            output = Path(directory) / "output"
            with self.assertRaises(ValueError):
                corpus.prepare(path, path, output)
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
