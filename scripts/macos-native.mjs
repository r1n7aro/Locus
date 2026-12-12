import { execFileSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import path from "node:path";

// The editor can run under Rosetta even when the desktop app runs natively.
// Always ship both slices and validate the C ABI before combining them.
export function buildMacDylib(crateDir, expectedExports) {
  const filename = `lib${path.basename(crateDir)}.dylib`;
  const targetDir = path.join(crateDir, "target");
  const destination = path.join(targetDir, "universal-apple-darwin", "release");
  const output = path.join(destination, filename);
  const slices = ["aarch64-apple-darwin", "x86_64-apple-darwin"].map((target) => {
    execFileSync("cargo", [
      "build", "--release", "--locked", "--target", target, "--target-dir", targetDir,
      "--manifest-path", path.join(crateDir, "Cargo.toml"),
    ], { stdio: "inherit" });
    const slice = path.join(targetDir, target, "release", filename);
    const symbols = execFileSync("nm", ["-gUj", slice], { encoding: "utf8" })
      .trim().split(/\s+/).map((name) => name.replace(/^_/, ""));
    const missing = expectedExports.filter((name) => !symbols.includes(name));
    const extra = symbols.filter((name) => name.startsWith("locus_") && !expectedExports.includes(name));
    if (missing.length || extra.length) {
      throw new Error(`${slice} ABI mismatch. Missing: ${missing.join(", ")}. Extra: ${extra.join(", ")}`);
    }
    return slice;
  });
  mkdirSync(destination, { recursive: true });
  execFileSync("lipo", ["-create", ...slices, "-output", output]);
  execFileSync("codesign", ["--force", "--sign", "-", output]);
  return output;
}
