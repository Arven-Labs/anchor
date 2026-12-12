import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import { WALLET_VIEWER_SETTINGS_KEY } from "../wallet-viewer/types";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { MODULES_KEY, type ModuleId, type ModuleState } from "./useModules";

export const NEEDS_ONBOARDING_KEY = ["needs-onboarding"] as const;

// Texto fixo por id do catálogo (o backend só manda ids). Espelha os módulos de `src-tauri/src/modules.rs`.
const COPY: Record<ModuleId, { title: string; description: string }> = {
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
  sync: { title: "Sync", description: "Keep your data in step across your devices." },
};

// Marcar um módulo marca o de que ele depende (o backend também faz isso, ao gravar).
function withRequirements(states: ModuleState[], selected: Set<ModuleId>, id: ModuleId): Set<ModuleId> {
  const next = new Set(selected);
  const add = (module: ModuleId) => {
    const state = states.find((s) => s.id === module);
    if (!state || state.core || next.has(module)) return;
    next.add(module);
    state.requires.forEach((required) => required === "teses" && add(required));
  };
  add(id);
  return next;
}

// Desmarcar um módulo desmarca os que dependem dele, até não sobrar nenhum.
function withoutDependents(states: ModuleState[], selected: Set<ModuleId>, id: ModuleId): Set<ModuleId> {
  const next = new Set(selected);
  next.delete(id);
  const lacksRequirement = (state: ModuleState) =>
    state.requires.some((required) => !next.has(required) && states.find((s) => s.id === required)?.core !== true);
  let changed = true;
  while (changed) {
    changed = false;
    for (const state of states) {
      if (next.has(state.id) && lacksRequirement(state)) {
        next.delete(state.id);
        changed = true;
      }
    }
  }
  return next;
}

// ADR 0009 — primeira abertura (banco novo): a pessoa escolhe o que usar, antes de existir Workspace.
// O backend grava a escolha inteira de uma vez e só aceita uma vez por instalação.
function OnboardingGate() {
  const queryClient = useQueryClient();
  const modulesQuery = useQuery<ModuleState[], AppError>({
    queryKey: MODULES_KEY,
    queryFn: () => invoke("get_modules"),
    // Sem retry: se a leitura falha, "Try again" e "Skip for now" aparecem na hora, não depois de ~7 s.
    retry: false,
  });
  const states = modulesQuery.data ?? [];
  // Sem escolha ainda, parte do que o catálogo liga por padrão (sem linha na tabela).
  const [chosen, setChosen] = useState<Set<ModuleId> | null>(null);
  const selected =
    chosen ?? new Set(states.filter((s) => !s.core && s.available && s.enabled).map((s) => s.id));

  const confirm = useMutation<ModuleState[], AppError, ModuleId[]>({
    mutationFn: (ids) => invoke("onboard_modules", { ids }),
    onSuccess: (saved) => {
      queryClient.setQueryData(MODULES_KEY, saved);
      queryClient.invalidateQueries({ queryKey: WALLET_VIEWER_SETTINGS_KEY });
      queryClient.setQueryData(NEEDS_ONBOARDING_KEY, false);
    },
    // Outra janela (ou um duplo clique) pode ter escolhido antes: relê, e se a escolha já existe o gate some.
    onError: () => {
      queryClient.invalidateQueries({ queryKey: NEEDS_ONBOARDING_KEY });
      queryClient.invalidateQueries({ queryKey: MODULES_KEY });
      queryClient.invalidateQueries({ queryKey: WALLET_VIEWER_SETTINGS_KEY });
    },
  });

  function toggle(id: ModuleId) {
    setChosen(selected.has(id) ? withoutDependents(states, selected, id) : withRequirements(states, selected, id));
  }

  return (
    <div className="flex min-h-[60vh] items-center justify-center">
      <Card className="w-full max-w-xl">
        <CardHeader>
          <CardTitle>What do you want to use?</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          <p className="text-sm text-muted-foreground">
            Pick the parts of Anchor you need. A part you leave out stays hidden and nothing is deleted. There is
            no screen to change this later yet.
          </p>
          {modulesQuery.isError && (
            <div className="flex flex-col gap-2">
              <p className="text-red-600">{modulesQuery.error.message}</p>
              <div className="flex gap-2">
                <Button type="button" variant="outline" onClick={() => modulesQuery.refetch()}>
                  Try again
                </Button>
                {/* Sem a lista não há o que escolher: segue com o padrão, sem gravar (a pergunta volta na próxima abertura). */}
                <Button
                  type="button"
                  variant="outline"
                  data-testid="onboarding-skip"
                  onClick={() => queryClient.setQueryData(NEEDS_ONBOARDING_KEY, false)}
                >
                  Skip for now
                </Button>
              </div>
            </div>
          )}
          <ul className="flex flex-col gap-3">
            {states.map((state) => {
              const copy = COPY[state.id];
              const fixed = state.core || !state.available;
              return (
                <li key={state.id}>
                  <label className="flex items-start gap-3 text-sm">
                    <input
                      type="checkbox"
                      className="mt-1"
                      data-testid={`onboarding-module-${state.id}`}
                      checked={state.core || selected.has(state.id)}
                      disabled={fixed || confirm.isPending}
                      onChange={() => toggle(state.id)}
                    />
                    <span className="flex flex-col">
                      <span className="font-medium">
                        {copy.title}
                        {state.core && <span className="ml-2 text-muted-foreground">always on</span>}
                        {!state.available && <span className="ml-2 text-muted-foreground">coming soon</span>}
                      </span>
                      <span className="text-muted-foreground">{copy.description}</span>
                      {state.id === "wallet_viewer" && (
                        <span className="text-muted-foreground" data-testid="onboarding-wallet-notice">
                          When on, balance checks go to public RPC providers, which see the address you ask about.
                          Bitcoin extended keys are derived here and only their addresses go to a public Esplora
                          indexer, which can see that they belong together.
                        </span>
                      )}
                    </span>
                  </label>
                </li>
              );
            })}
          </ul>
          {confirm.isError && <p className="text-red-600">{confirm.error.message}</p>}
          <Button
            type="button"
            data-testid="onboarding-continue"
            disabled={!modulesQuery.isSuccess || confirm.isPending}
            onClick={() => confirm.mutate([...selected])}
          >
            {confirm.isPending ? "Saving..." : "Continue"}
          </Button>
        </CardContent>
      </Card>
    </div>
  );
}

export default OnboardingGate;
