// Spread estimado de uma transferência entre moedas, contra uma taxa de referência. Informação: o spread já está
// dentro de `incoming` (o que chegou), então nada daqui vira lançamento nem muda saldo.
//
// `reference` e a taxa efetiva (`incoming / out`) estão na mesma unidade: moeda de destino por 1 da de origem.
// `percent` positivo = a transferência rendeu menos que a referência; negativo = rendeu mais.
// `amount` é na moeda de origem: o que saiu menos o que o recebido valeria à referência.
export type TransferSpread = { percent: number; amount: number };

export function transferSpread(out: number, incoming: number, reference: number): TransferSpread | null {
  if (!(out > 0) || !(incoming > 0) || !(reference > 0) || !Number.isFinite(reference)) return null;
  const effective = incoming / out;
  return { percent: (1 - effective / reference) * 100, amount: out - incoming / reference };
}
