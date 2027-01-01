// Pinned upstream MIT distribution. The standalone executable needs a new
// ad-hoc signature because the upstream signature references an app bundle.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync, renameSync, unlinkSync } from "node:fs";
import { fileURLToPath } from "node:url";

const binary = fileURLToPath(new URL("../src-tauri/resources/cua-driver/cua-driver", import.meta.url));
const upstream = "3bca0ed6c628c17e58d0d4fdb14b9a73defdc573994da4aac02513b80e773b05";
const release = "5a20e20d1decb87a411edbc9bacc5da3496761abd09033a50fba56fe5876c9b9";
const sha = data => createHash("sha256").update(data).digest("hex");
const tmp = binary + "." + process.pid + ".tmp";
if (process.platform !== "darwin") process.exit(0);

const source = process.env.DIEHAO_CUA_DRIVER;
if (!source && existsSync(binary) && sha(readFileSync(binary)) === "07646757340f3fd63c576e4c13c8cdbb8e9ed4dd50e3e4e567c96b2504c0b2aa") {
  execFileSync("/usr/bin/codesign", ["--verify", binary]);
  process.exit(0);
}
let bytes;
if (source) {
  bytes = readFileSync(source);
} else {
  const url = "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.73.7/cua-driver-rs-0.73.7-darwin-universal-binary.tar.gz";
  const response = await fetch(url, { signal: AbortSignal.timeout(120000) });
  if (!response.ok) throw Error("cua-driver download failed: " + response.status);
  const archive = Buffer.from(await response.arrayBuffer());
  if (sha(archive) !== release) throw Error("Invalid cua-driver archive digest");
  bytes = execFileSync("/usr/bin/tar", ["-xzOf", "-", "cua-driver"], { input: archive, maxBuffer: 90 * 1024 * 1024 });
}
if (sha(bytes) !== upstream) throw Error("Expected unmodified cua-driver 0.73.7 universal executable");
writeFileSync(tmp, bytes, { flag: "wx", mode: 0o755 });
try {
  execFileSync("/usr/bin/codesign", ["--force", "--sign", "-", "--identifier", "com.diehao.cua-driver", "--timestamp=none", tmp]);
  execFileSync("/usr/bin/codesign", ["--verify", tmp]);
  renameSync(tmp, binary);
} finally {
  if (existsSync(tmp)) unlinkSync(tmp);
}
