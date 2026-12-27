import assert from "node:assert/strict";
import { test } from "node:test";
import { latestJson, packageNames } from "./latest-json.mjs";

// Nomes reais dos anexos da v0.2.0.
const NAMES = [
  "Anchor_0.2.0_amd64.AppImage",
  "Anchor_0.2.0_amd64.deb",
  "Anchor-0.2.0-1.x86_64.rpm",
  "Anchor_0.2.0_x64_en-US.msi",
  "Anchor_0.2.0_x64-setup.exe",
  "Anchor_aarch64.app.tar.gz",
];

const input = (changes = {}) => ({
  version: "0.2.0",
  tag: "v0.2.0",
  repo: "Arven-Labs/anchor",
  pubDate: "2026-12-26T19:48:10.237Z",
  signatures: Object.fromEntries(NAMES.map((name) => [name, `sig de ${name}`])),
  ...changes,
});

test("os 6 pacotes assinados são os da v0.2.0", () => {
  assert.deepEqual([...packageNames("0.2.0")].sort(), [...NAMES].sort());
});

test("gera as 9 plataformas da v0.2.0, cada uma com a URL e a assinatura do seu pacote", () => {
  const manifest = latestJson(input());
  const expected = {
    "linux-x86_64": NAMES[0],
    "linux-x86_64-appimage": NAMES[0],
    "linux-x86_64-deb": NAMES[1],
    "linux-x86_64-rpm": NAMES[2],
    "windows-x86_64": NAMES[3],
    "windows-x86_64-msi": NAMES[3],
    "windows-x86_64-nsis": NAMES[4],
    "darwin-aarch64": NAMES[5],
    "darwin-aarch64-app": NAMES[5],
  };
  assert.equal(manifest.version, "0.2.0");
  assert.equal(manifest.notes, "");
  assert.equal(manifest.pub_date, "2026-12-26T19:48:10.237Z");
  assert.deepEqual(
    manifest.platforms,
    Object.fromEntries(
      Object.entries(expected).map(([platform, name]) => [
        platform,
        {
          url: `https://github.com/Arven-Labs/anchor/releases/download/v0.2.0/${name}`,
          signature: `sig de ${name}`,
        },
      ]),
    ),
  );
});

test("falha se faltar a assinatura de um pacote", () => {
  const { signatures } = input();
  delete signatures["Anchor_0.2.0_x64-setup.exe"];
  assert.throws(() => latestJson(input({ signatures })), /Anchor_0\.2\.0_x64-setup\.exe/);
});

test("falha se a assinatura vier vazia", () => {
  const { signatures } = input();
  signatures["Anchor_0.2.0_amd64.deb"] = "  \n";
  assert.throws(() => latestJson(input({ signatures })), /Anchor_0\.2\.0_amd64\.deb/);
});

test("falha se houver assinatura de um arquivo que não é pacote do updater", () => {
  const { signatures } = input();
  signatures["Anchor_0.2.0_aarch64.dmg"] = "sig";
  assert.throws(() => latestJson(input({ signatures })), /Anchor_0\.2\.0_aarch64\.dmg/);
});

test("falha se a tag não for a da versão", () => {
  assert.throws(() => latestJson(input({ tag: "v0.2.1" })), /v0\.2\.1/);
});
