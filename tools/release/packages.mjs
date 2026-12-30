import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const repo = "mthlpbs/Orbit-Download-Manager";
const home = "https://github.com/" + repo;
const id = "MithilaPrabashwara.OrbitDownloadManager";
const app = "Orbit Download Manager";
const description = "Windows download manager for files, videos and torrents.";
const product = "{EC0746F7-78D2-49DD-899D-3160324DC441}_is1";

export function packages(version, read) {
  if (!/^\d\d\.\d\d\.\d\d$/.test(version)) throw Error("Expected YY.MM.DD");
  const sums = read("SHA256SUMS.txt").toString().split(/\r?\n/);
  const architecture = {};
  const installers = [];
  function asset(name) {
    const hash = createHash("sha256").update(read(name)).digest("hex");
    if (!sums.includes(hash + "  " + name)) throw Error("Checksum mismatch for " + name);
    return { url: home + "/releases/download/" + version + "/" + name, hash };
  }
  for (const [arch, key] of Object.entries({ x64: "64bit", arm64: "arm64", x86: "32bit" })) {
    const suffix = arch === "x64" ? "" : "-" + arch;
    const base = "OrbitDownloadManager-" + version + "-";
    const dir = base + "portable" + suffix;
    // A maintainer may publish only the default x64 build.
    if (suffix && !sums.some(line => line.endsWith("  " + dir + ".zip") ||
      line.endsWith("  " + base + "setup" + suffix + ".exe"))) continue;
    architecture[key] = { ...asset(dir + ".zip"), extract_dir: dir };
    const setup = asset(base + "setup" + suffix + ".exe");
    installers.push(`- Architecture: ${arch}
  InstallerUrl: ${setup.url}
  InstallerSha256: ${setup.hash.toUpperCase()}`);
  }
  const scoop = {
    version, description, homepage: home, license: "GPL-3.0-or-later", architecture,
    bin: ["orbitdownloadmanager-cli.exe", "orbitdownloadmanager-mcp.exe"],
    shortcuts: [["orbitdownloadmanager.exe", app]], persist: "data"
  };
  const schema = "1.28.0";
  const manifest = (type, body) => `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${type}.${schema}.schema.json

PackageIdentifier: ${id}
PackageVersion: '${version}'
${body}
ManifestType: ${type}
ManifestVersion: ${schema}
`;
  const winget = {
    [id + ".yaml"]: manifest("version", "DefaultLocale: en-US"),
    [id + ".locale.en-US.yaml"]: manifest("defaultLocale", `PackageLocale: en-US
Publisher: Mithila Prabashwara
PublisherUrl: https://github.com/mthlpbs
PackageName: ${app}
PackageUrl: ${home}
License: GPL-3.0-or-later
LicenseUrl: ${home}/blob/${version}/LICENSE
ShortDescription: ${description}
ReleaseNotesUrl: ${home}/releases/tag/${version}`),
    [id + ".installer.yaml"]: manifest("installer", `InstallerType: inno
Scope: user
ProductCode: '${product}'
Installers:
${installers.join("\n")}`)
  };
  return { scoop, winget };
}

async function api(path, body, method = "POST", optional = false) {
  const response = await fetch("https://api.github.com/" + path, {
    method: body ? method : "GET",
    headers: { Authorization: "Bearer " + process.env.GH_TOKEN, "Content-Type": "application/json" },
    body: JSON.stringify(body)
  });
  if (optional && response.status === 404) return null;
  if (!response.ok) throw Error(path + " " + response.status + " " + await response.text());
  return response.json();
}

export async function updateBucket(scoop) {
  const path = "repos/" + repo + "/contents/bucket/orbit-download-manager.json";
  const old = await api(path, undefined, undefined, true);
  if (old && JSON.parse(Buffer.from(old.content, "base64").toString()).version >= scoop.version) {
    return console.log("Bucket is already current or newer");
  }
  await api(path, {
    message: "Update Scoop to " + scoop.version,
    sha: old?.sha,
    content: Buffer.from(JSON.stringify(scoop, null, 4) + "\n").toString("base64")
  }, "PUT");
}

export async function submit(version, files) {
  const upstream = "repos/microsoft/winget-pkgs";
  const dir = "manifests/m/" + id.replace(".", "/") + "/" + version;
  if (await api(upstream + "/contents/" + dir, undefined, undefined, true)) {
    return console.log("Already in WinGet");
  }
  const { login } = await api("user");
  const fork = "repos/" + login + "/winget-pkgs";
  const branch = "orbit-" + version;
  const head = login + ":" + branch;
  const existing = await api(upstream + "/pulls?head=" + encodeURIComponent(head));
  if (existing.length) return console.log(existing[0].html_url);
  const base = (await api(upstream)).default_branch;
  // Creating a fork ref from upstream HEAD can import workflow changes and require
  // extra token permissions. Use the fork's own tip only when it is an ancestor.
  const parent = await api(fork + "/commits/" + base);
  const comparison = await api(upstream + "/compare/" + parent.sha + "..." + base + "?per_page=1");
  if (!["ahead", "identical"].includes(comparison.status)) {
    throw Error("WinGet fork contains commits outside upstream. Review its " + base + " branch before submitting.");
  }
  const title = "New version: " + id + " version " + version;
  const tree = Object.entries(files).map(([name, content]) => ({
    path: dir + "/" + name, mode: "100644", type: "blob", content
  }));
  const snapshot = await api(fork + "/git/trees", { base_tree: parent.commit.tree.sha, tree });
  const commit = await api(fork + "/git/commits", {
    message: title, tree: snapshot.sha, parents: [parent.sha]
  });
  const ref = "refs/heads/" + branch;
  const previous = await api(fork + "/git/ref/heads/" + branch, undefined, undefined, true);
  if (!previous) await api(fork + "/git/refs", { ref, sha: commit.sha });
  else if ((await api(fork + "/git/commits/" + previous.object.sha)).tree.sha !== snapshot.sha) {
    throw Error("Existing fork branch differs. Review " + branch + " before retrying.");
  }
  console.log((await api(upstream + "/pulls", {
    head, base, title, body: "Release: " + home + "/releases/tag/" + version
  })).html_url);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const mode = process.argv[2];
  const { scoop, winget } = packages(process.env.TAG, name => readFileSync("dist/" + name));
  if (mode === "export-winget") {
    mkdirSync("winget", { recursive: true });
    for (const [name, contents] of Object.entries(winget)) writeFileSync("winget/" + name, contents);
  } else if (!process.env.GH_TOKEN) throw Error("Missing token for " + mode + ". See tools/release/README.md");
  else if (mode === "scoop") await updateBucket(scoop);
  else if (mode === "winget") await submit(scoop.version, winget);
  else throw Error("Specify scoop, winget or export-winget");
}
