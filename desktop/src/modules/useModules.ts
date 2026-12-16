import { invoke } from "@tauri-apps/api/core";
import { useQuery } from "@tanstack/react-query";
import type { AppError } from "../types";

// ADR 0009 — o front só esconde o que o backend já recusa (`MODULE_DISABLED`); a guarda de verdade
// mora no backend. Espelha `ModuleState` de `src-tauri/src/modules.rs`.
export type ModuleId =
  | "teses"
  | "carteira"
  | "financas"
  | "importacao"
  | "alertas"
  | "wallet_viewer"
  | "backup"
  | "sync";

export interface ModuleState {
  id: ModuleId;
  core: boolean;
  available: boolean;
  enabled: boolean;
  requires: ModuleId[];
}

export const MODULES_KEY = ["modules"] as const;

// Enquanto a leitura carrega ou se ela falha, vale o padrão do catálogo (o mesmo do backend para "sem
// linha"): assim as abas não piscam sumidas na abertura e uma falha nunca esconde nada por engano.
const OFF_BY_DEFAULT: ReadonlySet<ModuleId> = new Set(["wallet_viewer", "backup", "sync"]);

export function useModules(): { isEnabled: (id: ModuleId) => boolean } {
  const query = useQuery<ModuleState[], AppError>({
    queryKey: MODULES_KEY,
    queryFn: () => invoke("get_modules"),
  });
  const states = query.data;
  return {
    isEnabled: (id) => {
      const state = states?.find((m) => m.id === id);
      return state ? state.enabled : !OFF_BY_DEFAULT.has(id);
    },
  };
}
