import { invoke } from "@tauri-apps/api/core";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";
import { COPY } from "../modules/copy";
import { MODULES_KEY, type ModuleState } from "../modules/useModules";
import { WALLET_VIEWER_SETTINGS_KEY } from "../wallet-viewer/types";

// ADR 0009 — liga e desliga os módulos depois do onboarding. A regra mora no backend (`modules::set_enabled`):
// ele recusa núcleo, indisponível e desligar um módulo de que outro ainda depende; a tela só evita pedir o
// que ele recusaria. O wallet viewer tem seção própria (texto de privacidade e o único toggle): aqui só o estado.
interface ToggleVars {
  id: ModuleState["id"];
  enabled: boolean;
}

function ModulesSettingsSection() {
  const queryClient = useQueryClient();

  const modulesQuery = useQuery<ModuleState[], AppError>({
    queryKey: MODULES_KEY,
    queryFn: () => invoke("get_modules"),
  });

  const toggleMutation = useMutation<ModuleState[], AppError, ToggleVars>({
    mutationFn: ({ id, enabled }) => invoke("set_module_enabled", { id, enabled }),
    onSuccess: (saved) => {
      queryClient.setQueryData(MODULES_KEY, saved);
      // O que um módulo desligado esconde fica em cache: relê o que muda com ele (o wallet viewer grava
      // `app_modules` por baixo e só invalida a query dele).
      for (const key of [WALLET_VIEWER_SETTINGS_KEY, ["net-worth"], ["pending-counts"], ["bank-accounts"]]) {
        queryClient.invalidateQueries({ queryKey: key });
      }
    },
  });

  const states = modulesQuery.data ?? [];
  const dependentOn = (id: ModuleState["id"]) =>
    states.find((other) => other.enabled && other.requires.includes(id));

  return (
    <div className="flex flex-col gap-4">
      <h3 className="text-sm font-semibold text-muted-foreground">Modules</h3>
      <p className="text-sm text-muted-foreground">
        Choose the parts of Anchor you use. A part you turn off is hidden and nothing is deleted; turning it on
        again brings everything back.
      </p>
      {modulesQuery.isError && (
        <div className="flex flex-col gap-2">
          <p className="text-red-600">{modulesQuery.error.message}</p>
          <Button type="button" variant="outline" className="self-start" onClick={() => modulesQuery.refetch()}>
            Try again
          </Button>
        </div>
      )}
      {toggleMutation.isError && <p className="text-red-600">{toggleMutation.error.message}</p>}
      <ul className="flex flex-col gap-3">
        {states.map((state) => {
          const copy = COPY[state.id];
          const dependent = dependentOn(state.id);
          const toggleable = !state.core && state.available && state.id !== "wallet_viewer";
          const label = state.core ? "always on" : !state.available ? "coming soon" : state.enabled ? "On" : "Off";
          return (
            <li key={state.id} className="flex items-start justify-between gap-4 text-sm">
              <span className="flex flex-col">
                <span className="font-medium">{copy.title}</span>
                <span className="text-muted-foreground">{copy.description}</span>
                {state.id === "wallet_viewer" && (
                  <span className="text-muted-foreground">Turn it on or off in the Wallet viewer section.</span>
                )}
                {toggleable && state.enabled && dependent && (
                  <span className="text-muted-foreground" data-testid={`module-hint-${state.id}`}>
                    Turn off {COPY[dependent.id].title} first.
                  </span>
                )}
              </span>
              <span className="flex shrink-0 items-center gap-3">
                <span data-testid={`module-status-${state.id}`}>{label}</span>
                {toggleable && (
                  <Button
                    type="button"
                    variant={state.enabled ? "outline" : "default"}
                    disabled={toggleMutation.isPending || (state.enabled && dependent !== undefined)}
                    onClick={() => toggleMutation.mutate({ id: state.id, enabled: !state.enabled })}
                    data-testid={`module-toggle-${state.id}`}
                  >
                    {state.enabled ? "Turn off" : "Turn on"}
                  </Button>
                )}
              </span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

export default ModulesSettingsSection;
