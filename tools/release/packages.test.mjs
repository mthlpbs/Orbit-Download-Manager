import test from "node:test";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { packages, submit, updateBucket } from "./packages.mjs";

function fixture(suffixes) {
  const files = {};
  for (const suffix of suffixes) {
    for (const name of ["setup" + suffix + ".exe", "portable" + suffix + ".zip"]) {
      files["OrbitDownloadManager-26.01.02-" + name] = name;
    }
  }
  files["SHA256SUMS.txt"] = Object.entries(files).map(([name, data]) =>
    createHash("sha256").update(data).digest("hex") + "  " + name).join("\r\n");
  return files;
}

test("Windows packages use the padded tag and portable archive root", () => {
  const files = fixture(["", "-arm64", "-x86"]);
  const { scoop, winget } = packages("26.01.02", name => files[name]);
  assert.equal(Object.keys(winget).length, 3);
  for (const type of ["version", "installer", "defaultLocale"]) {
    const yaml = Object.values(winget).find(text => text.includes("ManifestType: " + type + "\n"));
    assert.equal(yaml.split("\n")[0],
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${type}.1.28.0.schema.json`);
    assert.ok(yaml.endsWith("ManifestVersion: 1.28.0\n"));
  }
  assert.equal(scoop.architecture.arm64.extract_dir, "OrbitDownloadManager-26.01.02-portable-arm64");
  assert.match(scoop.architecture["32bit"].url, /portable-x86\.zip$/);
  const installer = Object.values(winget).find(text => text.includes("InstallerType:"));
  assert.equal(installer.match(/InstallerSha256: [A-F0-9]{64}/g).length, 3);
  assert.match(installer, /26\.01\.02-setup\.exe/);
});

test("x64 release works and modified bytes fail verification", () => {
  const files = fixture([""]);
  const generate = () => packages("26.01.02", name => files[name]);
  assert.deepEqual(Object.keys(generate().scoop.architecture), ["64bit"]);
  files["OrbitDownloadManager-26.01.02-setup.exe"] = "changed";
  assert.throws(generate, /Checksum mismatch/);
});

test("retries skip newer Scoop versions and existing WinGet PRs", async t => {
  const replies = [
    { content: Buffer.from('{"version":"26.02.01"}').toString("base64") },
    null, { login: "example" }, [{ html_url: "existing PR" }]
  ];
  t.mock.method(globalThis, "fetch", async (_, options) => {
    assert.equal(options.method, "GET");
    const value = replies.shift();
    return Response.json(value, { status: value ? 200 : 404 });
  });
  await updateBucket({ version: "26.01.02" });
  await submit("26.01.02", {});
  assert.equal(replies.length, 0);
});

test("offline export verifies the release and writes exactly the three WinGet manifests", t => {
  const cwd = mkdtempSync(join(tmpdir(), "orbit-export-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const files = fixture([""]);
  mkdirSync(join(cwd, "dist"));
  for (const [name, data] of Object.entries(files)) writeFileSync(join(cwd, "dist", name), data);
  const run = () => execFileSync(process.execPath, [
    fileURLToPath(new URL("./packages.mjs", import.meta.url)), "export-winget"
  ], { cwd, env: { ...process.env, TAG: "26.01.02", GH_TOKEN: "" }, stdio: "pipe" });
  run();
  const expected = packages("26.01.02", name => files[name]).winget;
  assert.deepEqual(readdirSync(join(cwd, "winget")).sort(), Object.keys(expected).sort());
  for (const [name, text] of Object.entries(expected)) {
    assert.equal(readFileSync(join(cwd, "winget", name), "utf8"), text);
  }
  writeFileSync(join(cwd, "dist", "OrbitDownloadManager-26.01.02-setup.exe"), "tampered");
  assert.throws(run, /Checksum mismatch/);
});
