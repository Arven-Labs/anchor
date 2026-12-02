import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

// Custos digitados (IOF, tarifa, remessa): debitados da conta de origem, na moeda dela, além do
// valor enviado. Se o extrato já embute a tarifa no valor recebido, não digite de novo.
// Comum ao diálogo de nova transferência e ao de editar os custos de uma transferência já feita (ADR 0008).
export type CostKind = "iof" | "fee";

// `rate` é a taxa de IOF em % digitada pelo usuário, só para sugerir o valor; não é enviada ao backend.
// `notes` só atravessa: a tela não o edita, mas a edição devolve ao backend a observação que veio de lá.
export type CostDraft = { kind: CostKind; valor: string; rate: string; notes: string | null };

export function newCostDraft(): CostDraft {
  return { kind: "iof", valor: "", rate: "", notes: null };
}

// Sugestão de IOF: valor enviado × taxa ÷ 100, arredondado ao centavo. O app não afirma alíquota nenhuma.
function suggestIof(amountSent: number, ratePercent: number): string {
  return (Math.round(((amountSent * ratePercent) / 100) * 100) / 100).toFixed(2);
}

function TransferCostsEditor({
  costs,
  onChange,
  currency,
  amountSent,
}: {
  costs: CostDraft[];
  onChange: (costs: CostDraft[]) => void;
  /** Moeda da conta de origem (os custos são nela); `undefined` enquanto a origem não foi escolhida. */
  currency: string | undefined;
  /** Valor enviado, base do botão "Calculate" do IOF. */
  amountSent: number;
}) {
  function updateCost(index: number, patch: Partial<CostDraft>) {
    onChange(costs.map((c, i) => (i === index ? { ...c, ...patch } : c)));
  }

  return (
    <div className="flex flex-col gap-2" data-testid="transfer-costs">
      <p className="text-sm text-muted-foreground">
        Costs{currency ? ` (${currency}, charged to the origin account)` : ""}: IOF, fees or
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
                disabled={!(amountSent > 0) || !(Number(cost.rate) > 0)}
                onClick={() =>
                  updateCost(index, { valor: suggestIof(amountSent, Number(cost.rate)) })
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
            onClick={() => onChange(costs.filter((_, i) => i !== index))}
          >
            Remove
          </Button>
        </div>
      ))}
      {currency !== undefined && currency !== "BRL" && costs.some((c) => c.kind === "iof") && (
        <p className="text-xs text-muted-foreground" data-testid="transfer-iof-base-hint">
          The suggestion uses the amount sent ({currency}). IOF applies to the value of
          the exchange in BRL, so adjust the amount if your statement differs.
        </p>
      )}
      <Button
        type="button"
        variant="outline"
        className="w-fit"
        data-testid="transfer-cost-add"
        onClick={() => onChange([...costs, newCostDraft()])}
      >
        Add cost
      </Button>
    </div>
  );
}

export default TransferCostsEditor;
