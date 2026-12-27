// Monta o latest.json que o updater do app lê (antes quem gerava era o tauri-action).
// Uso: node latest-json.mjs <pasta com os .sig> <versão> <tag> <dono/repo> <saída>
//      node latest-json.mjs --names <versão>   (os pacotes que o workflow tem de assinar)
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// pacote → chaves de plataforma, como o tauri-action publicou a v0.2.0.
const packages = (version) => ({
  [`Anchor_${version}_amd64.AppImage`]: ["linux-x86_64", "linux-x86_64-appimage"],
  [`Anchor_${version}_amd64.deb`]: ["linux-x86_64-deb"],
  [`Anchor-${version}-1.x86_64.rpm`]: ["linux-x86_64-rpm"],
  [`Anchor_${version}_x64_en-US.msi`]: ["windows-x86_64", "windows-x86_64-msi"],
  [`Anchor_${version}_x64-setup.exe`]: ["windows-x86_64-nsis"],
  "Anchor_aarch64.app.tar.gz": ["darwin-aarch64", "darwin-aarch64-app"],
});

export function packageNames(version) {
  return Object.keys(packages(version));
}

export function latestJson({ version, tag, repo, pubDate, signatures }) {
  if (tag !== `v${version}`) throw new Error(`A tag ${tag} não é a da versão ${version}`);
  const table = packages(version);
  const unknown = Object.keys(signatures).filter((name) => !Object.hasOwn(table, name));
  if (unknown.length) throw new Error(`Assinatura de arquivo que não é pacote: ${unknown.join(", ")}`);

  const platforms = {};
  for (const [name, keys] of Object.entries(table)) {
    const signature = signatures[name];
    if (!signature?.trim()) throw new Error(`Falta a assinatura de ${name}`);
    const url = `https://github.com/${repo}/releases/download/${tag}/${name}`;
    for (const key of keys) platforms[key] = { url, signature };
  }
  return { version, notes: "", pub_date: pubDate, platforms };
}

function main([dir, version, tag, repo, out]) {
  if (dir === "--names") return console.log(packageNames(version).join("\n"));
  const signatures = Object.fromEntries(
    readdirSync(dir)
      .filter((file) => file.endsWith(".sig"))
      .map((file) => [file.slice(0, -".sig".length), readFileSync(join(dir, file), "utf8")]),
  );
  const manifest = latestJson({ version, tag, repo, signatures, pubDate: new Date().toISOString() });
  writeFileSync(out, `${JSON.stringify(manifest, null, 2)}\n`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
