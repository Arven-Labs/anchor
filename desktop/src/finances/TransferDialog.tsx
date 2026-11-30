import { useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useMutation, useQuery } from "@tanstack/react-query";
import type { AppError } from "../types";
import type { BankAccountView } from "./types";
import { transferSpread } from "./transferSpread";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import Field from "../components/Field";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

// Fase 19 — transferência entre contas. Mesma moeda: um valor só (o que sai é o
// que chega). Moedas diferentes: o usuário digita o que saiu e o que chegou, como
// no extrato, e a taxa efetiva é só informativa (spread e tarifa já embutidos).

type TransferResult = {
  transfer_id: number;
  from_currency: string;
  to_currency: string;
  effective_rate: number | null;
};

// Custos digitados (IOF, tarifa, remessa): debitados da conta de origem, na moeda dela, além do
// valor enviado. Se o extrato já embute a tarifa no valor recebido, não digite de novo.
type CostKind = "iof" | "fee";

// `rate` é a taxa de IOF em % digitada pelo usuário, só para sugerir o valor; não é enviada ao backend.
type CostDraft = { kind: CostKind; valor: string; rate: string };

// Sugestão de IOF: valor enviado × taxa ÷ 100, arredondado ao centavo. O app não afirma alíquota nenhuma.
function suggestIof(amountSent: number, ratePercent: number): string {
  return (Math.round(((amountSent * ratePercent) / 100) * 100) / 100).toFixed(2);
}

type CreateTransferRequest = {
  workspace_id: number;
  from_account_id: number;
  to_account_id: number;
  valor_saida: number;
  valor_entrada: number;
  transaction_date: string;
  notes: string | null;
  costs: { kind: CostKind; valor: number; notes: string | null }[];
  // Referência de câmbio (destino por 1 de origem), gravada com a transferência; só entre moedas diferentes.
  fx_reference: number | null;
};

function todayIso(): string {
  return new Date().toISOString().slice(0, 10);
}

function accountOption(account: BankAccountView): string {
  return `${account.nome} (${account.titular}) · ${account.currency}`;
}

function TransferDialog({
  workspaceId,
  accounts,
  open,
  onOpenChange,
  onDone,
}: {
  workspaceId: number;
  accounts: BankAccountView[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onDone: () => void;
}) {
  const [fromId, setFromId] = useState("");
  const [toId, setToId] = useState("");
  const [amountOut, setAmountOut] = useState("");
  const [amountIn, setAmountIn] = useState("");
  const [date, setDate] = useState(todayIso());
  const [notes, setNotes] = useState("");
  const [costs, setCosts] = useState<CostDraft[]>([]);
  // Taxa de referência digitada; `null` = ainda não mexeu, vale a sugestão do histórico (se houver).
  const [referenceDraft, setReferenceDraft] = useState<string | null>(null);

  const from =accounts.find((a) => String(a.id) === fromId);
  const to = accounts.find((a) => String(a.id) === toId);
  const crossCurrency = from !== undefined && to !== undefined && from.currency !== to.currency;
  const out = Number(amountOut);
  const incoming = crossCurrency ? Number(amountIn) : out;
  const rate = crossCurrency && out > 0 && incoming > 0 ? incoming / out : null;

  // Sugestão de referência: fechamento diário do par, só com ponto a até 3 dias da data (senão `null`).
  const suggestionQuery = useQuery<number | null, AppError>({
    queryKey: ["fx-reference", from?.currency, to?.currency, date],
    queryFn: () =>
      invoke("suggest_fx_reference", {
        fromCurrency: from?.currency,
        toCurrency: to?.currency,
        date,
      }),
    // `open`: o componente fica montado com o diálogo fechado; sem isso o resultado antigo ficaria em cache
    // mesmo depois de uma coleta de câmbio nova. Ao abrir, busca de novo.
    enabled: open && crossCurrency && /^\d{4}-\d{2}-\d{2}$/.test(date),
  });
  const suggestion = crossCurrency ? (suggestionQuery.data ?? null) : null;
  const reference = referenceDraft ?? (suggestion !== null ? suggestion.toFixed(4) : "");
  const referenceValue = Number(reference);
  const spread = rate !== null ? transferSpread(out, incoming, referenceValue) : null;
  const explicitCosts = costs.reduce((sum, c) => sum + (Number(c.valor) > 0 ? Number(c.valor) : 0), 0);

  const mutation = useMutation<TransferResult, AppError, CreateTransferRequest>({
    mutationFn: (request) => invoke("create_transfer", { request }),
    onSuccess: () => {
      onDone();
      setFromId("");
      setToId("");
      setAmountOut("");
      setAmountIn("");
      setNotes("");
      setCosts([]);
      setReferenceDraft(null);
      onOpenChange(false);
    },
  });

  function updateCost(index: number, patch: Partial<CostDraft>) {
    setCosts((current) => current.map((c, i) => (i === index ? { ...c, ...patch } : c)));
  }

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    mutation.mutate({
      workspace_id: workspaceId,
      from_account_id: Number(fromId),
      to_account_id: Number(toId),
      valor_saida: out,
      valor_entrada: incoming,
      transaction_date: date,
      notes: notes.trim() === "" ? null : notes,
      costs: costs.map((c) => ({ kind: c.kind, valor: Number(c.valor), notes: null })),
      fx_reference: crossCurrency && referenceValue > 0 ? referenceValue : null,
    });
  }

  const costsValid = costs.every((c) => Number(c.valor) > 0);
  const canSubmit =
    from !== undefined &&
    to !== undefined &&
    fromId !== toId &&
    out > 0 &&
    incoming > 0 &&
    costsValid;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>New transfer</DialogTitle>
        </DialogHeader>

        <form onSubmit={handleSubmit} className="flex flex-col gap-4">
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label="From account">
              <Select value={fromId} onValueChange={setFromId}>
                <SelectTrigger className="w-full" data-testid="transfer-from">
                  <SelectValue placeholder="Select an account" />
                </SelectTrigger>
                <SelectContent>
                  {accounts.map((account) => (
                    <SelectItem key={account.id} value={String(account.id)}>
                      {accountOption(account)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field label="To account">
              <Select value={toId} onValueChange={setToId}>
                <SelectTrigger className="w-full" data-testid="transfer-to">
                  <SelectValue placeholder="Select an account" />
                </SelectTrigger>
                <SelectContent>
                  {accounts.map((account) => (
                    <SelectItem key={account.id} value={String(account.id)}>
                      {accountOption(account)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          </div>

          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label={crossCurrency && from ? `Amount sent (${from.currency})` : "Amount"}>
              <Input
                required
                type="number"
                step="any"
                min="0"
                data-testid="transfer-amount-out"
                value={amountOut}
                onChange={(e) => setAmountOut(e.currentTarget.value)}
              />
            </Field>
            {crossCurrency && to && (
              <Field label={`Amount received (${to.currency})`}>
                <Input
                  required
                  type="number"
                  step="any"
                  min="0"
                  data-testid="transfer-amount-in"
                  value={amountIn}
                  onChange={(e) => setAmountIn(e.currentTarget.value)}
                />
              </Field>
            )}
          </div>

          {rate !== null && from && to && (
            <p className="text-sm text-muted-foreground" data-testid="transfer-rate">
              Effective rate: 1 {from.currency} = {rate.toFixed(4)} {to.currency}
            </p>
          )}

          {crossCurrency && from && to && (
            <Field label={`Reference rate (1 ${from.currency} = ? ${to.currency}), optional`}>
              <Input
                type="number"
                step="any"
                min="0"
                data-testid="transfer-reference"
                value={reference}
                onChange={(e) => setReferenceDraft(e.currentTarget.value)}
              />
              <p className="text-xs text-muted-foreground" data-testid="transfer-reference-hint">
                {referenceDraft === null && suggestion !== null
                  ? "Suggested from the daily close of the pair, which can differ from the rate you got: type the rate you saw to estimate the spread."
                  : "Used to estimate the spread and kept with the transfer. It does not change any balance."}
              </p>
            </Field>
          )}

          <div className="flex flex-col gap-2" data-testid="transfer-costs">
            <p className="text-sm text-muted-foreground">
              Costs{from ? ` (${from.currency}, charged to the origin account)` : ""}: IOF, fees or
              remittance. Skip what your statement already shows inside the received amount.
            </p>
            {costs.map((cost, index) => (
              <div key={index} className="flex items-center gap-2">
                <Select
                  value={cost.kind}
                  onValueChange={(value) => updateCost(index, { kind: value as CostKind })}
                >
                  <SelectTrigger className="w-40" data-testid={`transfer-cost-kind-${index}`}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="iof">IOF</SelectItem>
                    <SelectItem value="fee">Fee / remittance</SelectItem>
                  </SelectContent>
                </Select>
                {cost.kind === "iof" && (
                  <>
                    <Input
                      type="number"
                      step="any"
                      min="0"
                      className="w-28"
                      placeholder="IOF rate (%)"
                      data-testid={`transfer-cost-rate-${index}`}
                      value={cost.rate}
                      onChange={(e) => updateCost(index, { rate: e.currentTarget.value })}
                    />
                    <Button
                      type="button"
                      variant="outline"
                      data-testid={`transfer-cost-calc-${index}`}
                      disabled={!(out > 0) || !(Number(cost.rate) > 0)}
                      onClick={() =>
                        updateCost(index, { valor: suggestIof(out, Number(cost.rate)) })
                      }
                    >
                      Calculate
                    </Button>
                  </>
                )}
                <Input
                  required
                  type="number"
                  step="any"
                  min="0"
                  placeholder="Amount"
                  data-testid={`transfer-cost-valor-${index}`}
                  value={cost.valor}
                  onChange={(e) => updateCost(index, { valor: e.currentTarget.value })}
                />
                <Button
                  type="button"
                  variant="outline"
                  data-testid={`transfer-cost-remove-${index}`}
                  onClick={() => setCosts((current) => current.filter((_, i) => i !== index))}
                >
                  Remove
                </Button>
              </div>
            ))}
            {from !== undefined && from.currency !== "BRL" && costs.some((c) => c.kind === "iof") && (
              <p className="text-xs text-muted-foreground" data-testid="transfer-iof-base-hint">
                The suggestion uses the amount sent ({from.currency}). IOF applies to the value of
                the exchange in BRL, so adjust the amount if your statement differs.
              </p>
            )}
            <Button
              type="button"
              variant="outline"
              className="w-fit"
              data-testid="transfer-cost-add"
              onClick={() =>
                setCosts((current) => [...current, { kind: "iof", valor: "", rate: "" }])
              }
            >
              Add cost
            </Button>
          </div>

          {spread !== null && from && (
            <div className="flex flex-col gap-1 text-sm" data-testid="transfer-spread-box">
              <p data-testid="transfer-spread">
                {spread.percent >= 0
                  ? `Estimated spread: ${spread.percent.toFixed(2)}% (≈ ${spread.amount.toFixed(2)} ${from.currency}, already inside the amounts)`
                  : `Better than the reference by ${Math.abs(spread.percent).toFixed(2)}% (≈ ${Math.abs(spread.amount).toFixed(2)} ${from.currency})`}
              </p>
              {explicitCosts > 0 && (
                <p data-testid="transfer-total-cost">
                  Estimated total cost: {(spread.amount + explicitCosts).toFixed(2)} {from.currency} (spread + costs)
                </p>
              )}
            </div>
          )}

          <Field label="Date">
            <Input
              required
              type="date"
              value={date}
              onChange={(e) => setDate(e.currentTarget.value)}
            />
          </Field>
          <Field label="Notes (optional)">
            <Input value={notes} onChange={(e) => setNotes(e.currentTarget.value)} />
          </Field>

          {mutation.isError && <p className="text-red-600">{mutation.error.message}</p>}

          <Button
            type="submit"
            data-testid="transfer-submit"
            disabled={!canSubmit || mutation.isPending}
            className="w-fit"
          >
            {mutation.isPending ? "Transferring..." : "Transfer"}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export default TransferDialog;
