// E2E do Anchor com WebdriverIO + tauri-driver (WebKitWebDriver no Linux).
// Sobe o binário **debug** do app (`tauri build --debug --no-bundle`: o
// frontend vem embutido e `debug_assertions` fica ligado) apontando pra um
// banco descartável via `ANCHOR_DB_PATH`.
// O app migra o banco sozinho ao abrir (`db::connect`).

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import { generateKeyPair, UPDATER_PORT } from "./specs/updater-keys.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const appBinary =
  process.env.ANCHOR_E2E_BINARY ?? path.resolve(here, "../src-tauri/target/debug/anchor");
const artifactsDir = path.resolve(here, "artifacts");

// Um banco novo por execução. A config é carregada no processo principal e no
// worker; só o do worker importa (é ele quem sobe o tauri-driver e, por herança
// de ambiente, o app), então cada um ter o próprio diretório não atrapalha.
const dbDir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-"));
process.env.ANCHOR_DB_PATH = path.join(dbDir, "anchor.db");
// O app data dir (estado do backup, anexos) também fica num diretório descartável por worker: o
// spec da chave grava `anchor-backup-state/` e não pode tocar o `~/.local/share` real de quem roda o E2E.
const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-data-"));
process.env.XDG_DATA_HOME = dataDir;
// A ingestão diária buscaria na rede ao abrir o app e seguraria o trinco das
// coletas; os testes disparam as próprias.
process.env.ANCHOR_DISABLE_INGESTION = "1";

let tauriDriver;

// Cada spec roda num worker próprio (app novo, banco novo) e reaproveita a
// porta 4444, então o driver do spec anterior precisa ter terminado antes do
// próximo subir.
function stopTauriDriver() {
  const driver = tauriDriver;
  tauriDriver = undefined;
  if (!driver) return Promise.resolve();
  return new Promise((resolve) => {
    driver.once("exit", resolve);
    driver.kill();
    setTimeout(resolve, 5_000);
  });
}

// Versão síncrona pros hooks de saída do processo.
function killTauriDriver() {
  tauriDriver?.kill();
  tauriDriver = undefined;
}

export const config = {
  runner: "local",
  host: "127.0.0.1",
  port: 4444,
  specs: ["./specs/**/*.e2e.mjs"],
  maxInstances: 1,
  capabilities: [
    {
      maxInstances: 1,
      "tauri:options": { application: appBinary },
    },
  ],
  logLevel: "warn",
  reporters: ["spec"],
  framework: "mocha",
  // O WDIO impõe este limite a cada caso e ignora o `this.timeout()` de dentro dele (o "Update now" do `settings` declarava
  // 240 s e foi cortado em 120 s). Um caso com rede real (Update now espera até 180 s) precisa dele maior; custa só a espera
  // de um caso que travou de verdade.
  mochaOpts: { ui: "bdd", timeout: 240_000 },
  waitforTimeout: 20_000,

  beforeSession: (_config, _capabilities, specs) => {
    // O spec do updater (P9) precisa que o app, ao abrir, já aponte para o servidor local do
    // teste e confie numa chave descartável: o app lê o ambiente que herda do tauri-driver.
    // Só esse worker recebe isso; os outros specs seguem com o endpoint de verdade.
    if (specs?.some((spec) => spec.includes("update-install"))) {
      const keysDir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-updater-"));
      const trusted = generateKeyPair(keysDir, "trusted");
      process.env.ANCHOR_UPDATER_ENDPOINT = `http://127.0.0.1:${UPDATER_PORT}/latest.json`;
      process.env.ANCHOR_UPDATER_PUBKEY = trusted.publicKey;
      process.env.ANCHOR_E2E_UPDATER_KEY = trusted.privatePath;
    }
    const bin = path.resolve(os.homedir(), ".cargo", "bin", "tauri-driver");
    tauriDriver = spawn(bin, [], { stdio: [null, process.stdout, process.stderr] });
    tauriDriver.on("error", (error) => {
      console.error("failed to start tauri-driver:", error);
      process.exit(1);
    });
  },

  // Em falha, guarda uma captura de tela (o CI sobe a pasta como artefato).
  afterTest: async (test, _context, { passed }) => {
    if (passed) return;
    fs.mkdirSync(artifactsDir, { recursive: true });
    const name = test.title.replace(/[^a-z0-9]+/gi, "-").toLowerCase();
    await browser.saveScreenshot(path.join(artifactsDir, `${name}.png`));
  },

  afterSession: () => stopTauriDriver(),
};

process.on("exit", killTauriDriver);
process.on("SIGINT", () => {
  killTauriDriver();
  process.exit();
});
process.on("SIGTERM", () => {
  killTauriDriver();
  process.exit();
});
