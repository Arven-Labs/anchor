import type { ModuleId } from "./useModules";

// Texto fixo por id do catálogo (o backend só manda ids). Espelha os módulos de `src-tauri/src/modules.rs`;
// o onboarding e Settings → Modules mostram o mesmo texto.
export const COPY: Record<ModuleId, { title: string; description: string }> = {
  teses: { title: "Theses", description: "Write and keep the reasoning behind each asset." },
  carteira: { title: "Portfolio", description: "Track your holdings, trades, income and taxes." },
  financas: { title: "General Finances", description: "Accounts, transfers, loans and your net worth." },
  importacao: { title: "Import", description: "Bring in statements, broker files and yield estimates for review." },
  alertas: {
    title: "Alerts",
    description: "Rules that watch stock prices and crypto indicators and warn you when one triggers.",
  },
  wallet_viewer: {
    title: "Wallet viewer",
    description:
      "A read-only view of public wallet addresses (Ethereum and Base) and Bitcoin extended keys. Never signs anything.",
  },
  backup: {
    title: "Encrypted backup",
    description: "Back up all your Anchor data to a folder you choose, encrypted with a key only you hold.",
  },
  sync: { title: "Sync", description: "Keep your data in step across your devices." },
};
