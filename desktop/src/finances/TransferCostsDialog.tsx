import { useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useMutation } from "@tanstack/react-query";
import type { AppError } from "../types";
import TransferCostsEditor, { type CostDraft } from "./TransferCostsEditor";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";

// ADR 0008 — editar o custo de uma transferência já feita. A lista inteira de custos substitui a de antes
// (lista vazia remove todos); as pernas, a data e a referência de câmbio da transferência não mudam.
// O pai monta este diálogo só enquanto edita uma transferência (`key` por transferência): o estado inicial vem
// dos custos atuais e não sobra rascunho de uma edição para a outra.

type UpdateTransferCostsRequest = {
  workspace_id: number;
  transfer_id: number;
  costs: { kind: CostDraft["kind"]; valor: number; notes: string | null }[];
};

function TransferCostsDialog({
  workspaceId,
  transferId,
  currency,
  amountSent,
  initialCosts,
  onOpenChange,
  onDone,
}: {
  workspaceId: number;
  transferId: number;
  /** Moeda da conta de origem: os custos são nela. */
  currency: string;
  /** Valor enviado pela transferência (base do "Calculate" do IOF). */
  amountSent: number;
  initialCosts: CostDraft[];
  onOpenChange: (open: boolean) => void;
  onDone: () => void;
}) {
  const [costs, setCosts] = useState<CostDraft[]>(initialCosts);

  const mutation = useMutation<void, AppError, UpdateTransferCostsRequest>({
    mutationFn: (request) => invoke("update_transfer_costs", { request }),
    onSuccess: () => {
      onDone();
      onOpenChange(false);
    },
  });

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    mutation.mutate({
      workspace_id: workspaceId,
      transfer_id: transferId,
      costs: costs.map((c) => ({ kind: c.kind, valor: Number(c.valor), notes: c.notes })),
    });
  }

  const costsValid = costs.every((c) => Number(c.valor) > 0);

  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Edit costs</DialogTitle>
        </DialogHeader>

        <form onSubmit={handleSubmit} className="flex flex-col gap-4">
          <TransferCostsEditor
            costs={costs}
            onChange={setCosts}
            currency={currency}
            amountSent={amountSent}
          />
          <p className="text-xs text-muted-foreground">
            Replaces the costs of this transfer. The amounts, accounts and date of the transfer
            do not change; to change those, delete the transfer and create it again.
          </p>

          {mutation.isError && <p className="text-red-600">{mutation.error.message}</p>}

          <Button
            type="submit"
            data-testid="transfer-costs-submit"
            disabled={!costsValid || mutation.isPending}
            className="w-fit"
          >
            {mutation.isPending ? "Saving..." : "Save costs"}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export default TransferCostsDialog;
