// Run in an x64 MSVC developer shell with the official 2.2.2-A SDK extracted.
// Builds and stages the optional module. Never launches a live worker.
import {spawnSync} from "node:child_process";
import {createHash} from "node:crypto";
import {copyFileSync, mkdirSync, readFileSync} from "node:fs";
import {join, resolve} from "node:path";

if (process.platform !== "win32" || process.arch !== "x64" || !process.argv[2]) {
  throw new Error("需要 Windows x64 和 WinDivert SDK 目录 / Expected Windows x64 and an extracted WinDivert SDK directory");
}
const root = resolve(import.meta.dirname, "../..");
const sdk = resolve(process.argv[2]);
const target = resolve(root, process.env.CARGO_TARGET_DIR || "target");
const stage = join(target, "release", "app-routing");
const temp = join(target, "app-routing-build");
const files = [
  ["include/windivert.h", "5017a1768c1592fd664c0c2d3d2d30f81fad4ab98d322b1914c6f0a33fcacdf9"],
  ["x64/WinDivert.dll", "c1e060ee19444a259b2162f8af0f3fe8c4428a1c6f694dce20de194ac8d7d9a2"],
  ["x64/WinDivert64.sys", "8da085332782708d8767bcace5327a6ec7283c17cfb85e40b03cd2323a90ddc2"],
];
const sha = (path) => createHash("sha256").update(readFileSync(path)).digest("hex");
for (const [name, digest] of files) {
  if (sha(join(sdk, name)) !== digest) throw new Error("文件校验失败 / File mismatch: " + name);
}
function run(file, args, env = process.env) {
  const result = spawnSync(file, args, {cwd: root, stdio: "inherit", windowsHide: true, env});
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
mkdirSync(temp, {recursive:true});
const exe = join(temp, "ArgusRouting.exe");
run("cl.exe", ["/std:c++20", "/EHsc", "/O2", "/MT", "/utf-8", "/nologo", "/W3",
  "/I" + join(sdk, "include"), "/Fo" + join(temp, "main.obj"), "/Fe" + exe,
  "tools/app-routing/main.cpp", "/link", "/DYNAMICBASE", "/NXCOMPAT", "/Brepro"]);
run(exe, ["--self-test"]);
const digest = sha(exe);
console.log("分流模块离线测试通过 / Routing self-test passed", digest);
if (!process.argv.includes("--self-test-only")) {
  run(process.execPath, ["scripts/build.mjs"], {...process.env, ARGUS_ROUTING_SHA256:digest});
  mkdirSync(stage, {recursive:true});
  for (const name of ["WinDivert.dll", "WinDivert64.sys"]) {
    copyFileSync(join(sdk, "x64", name), join(stage, name));
  }
  copyFileSync(join(sdk, "LICENSE"), join(stage,"WinDivert-LICENSE.txt"));
  copyFileSync(exe,join(stage, "ArgusRouting.exe"));
}
