import { Fragment, useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import type { GeneralTransactionCategory } from "./types";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import Field from "../components/Field";
import { useBaseCurrency } from "./useBaseCurrency";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

type CreateCategoryRequest = {
  workspace_id: number;
  nome: string;
  limite_mensal: number | null;
};

type UpdateCategoryRequest = {
  general_transaction_category_id: number;
  nome: string;
  limite_mensal: number | null;
};

// O custo de uma transferência (IOF ou tarifa) é reconhecido pelo nome da categoria, "Taxes" ou "Fees" (mesma regra
// de `costKindOf` em `GeneralTransactionSection.tsx`): sem ela, o custo não se edita (ADR 0008).
function isTransferCostCategory(nome: string): boolean {
  return nome === "Taxes" || nome === "Fees";
}

// Fase 12 — cadastro de categorias, Sessão 71 (feedback do dono do projeto
// depois do teste ao vivo do núcleo: escolher numa lista em vez de digitar
// texto livre a cada lançamento). Popup em vez de aba própria — pedido
// explícito do dono do projeto, gerenciar a partir da tela de Transactions
// mesmo. Limite de orçamento mensal (recorrente, mesmo valor todo mês) e
// edição adicionados na Sessão 75 — fatia deixada de fora de propósito na
// primeira versão.
function CategoryManagerDialog({
  workspaceId,
  open,
  onOpenChange,
}: {
  workspaceId: number;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const [nome, setNome] = useState("");
  const [limiteMensal, setLimiteMensal] = useState("");
  const [confirmingDeleteId, setConfirmingDeleteId] = useState<number | null>(null);
  const [editingId, setEditingId] = useState<number | null>(null);
  const [editNome, setEditNome] = useState("");
  const [editLimiteMensal, setEditLimiteMensal] = useState("");
  // O navegador devolve "" para um texto que não é número (`1e400`, `1e`): sem esta marca o Salvar leria "" como
  // "sem limite" e apagaria o limite que a categoria já tinha.
  const [editLimiteInvalido, setEditLimiteInvalido] = useState(false);

  const queryClient = useQueryClient();

  const categoriesQuery = useQuery<GeneralTransactionCategory[], AppError>({
    queryKey: ["general-transaction-categories", workspaceId],
    queryFn: () => invoke("list_general_transaction_categories", { workspaceId }),
  });

  const baseCurrency = useBaseCurrency(workspaceId);
  const missingFx = (categoriesQuery.data ?? []).reduce((sum, c) => sum + c.spent_missing_fx, 0);

  function invalidate() {
    queryClient.invalidateQueries({
      queryKey: ["general-transaction-categories", workspaceId],
    });
  }

  const createMutation = useMutation<GeneralTransactionCategory, AppError, CreateCategoryRequest>({
    mutationFn: (request) => invoke("create_general_transaction_category", { request }),
    onSuccess: () => {
      invalidate();
      setNome("");
      setLimiteMensal("");
    },
  });

  const updateMutation = useMutation<GeneralTransactionCategory, AppError, UpdateCategoryRequest>({
    mutationFn: (request) => invoke("update_general_transaction_category", { request }),
    onSuccess: () => {
      invalidate();
      setEditingId(null);
    },
  });

  const deleteMutation = useMutation<void, AppError, number>({
    mutationFn: (generalTransactionCategoryId) =>
      invoke("delete_general_transaction_category", { generalTransactionCategoryId }),
    onSuccess: () => {
      invalidate();
      // Os lançamentos da categoria apagada passaram a ter `category_id` nulo: a lista em cache ainda leva o
      // id velho, e salvar uma dessas linhas o gravaria de volta (o backend não confere que a categoria existe).
      queryClient.invalidateQueries({ queryKey: ["general-transactions", workspaceId] });
      setConfirmingDeleteId(null);
    },
  });

  // Um erro de mutation por vez: o erro de uma ação não fica na tela depois de a pessoa seguir para outra. Só reseta
  // a mutation que está em erro: `reset()` numa mutation em voo a tira do observador e reabilitaria o botão dela.
  function clearMutationErrors() {
    if (createMutation.isError) createMutation.reset();
    if (updateMutation.isError) updateMutation.reset();
    if (deleteMutation.isError) deleteMutation.reset();
  }

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    clearMutationErrors();
    createMutation.mutate({
      workspace_id: workspaceId,
      nome,
      limite_mensal: limiteMensal !== "" ? Number(limiteMensal) : null,
    });
  }

  function handleDeleteClick(id: number) {
    clearMutationErrors();
    if (confirmingDeleteId === id) {
      deleteMutation.mutate(id);
    } else {
      setConfirmingDeleteId(id);
    }
  }

  function handleOpenChange(nextOpen: boolean) {
    // O diálogo fica montado depois de fechado: sem isto, reabrir encontraria o "Confirm?" ainda armado, e um clique
    // apagaria a categoria sem a pessoa ter relido o aviso. A edição em andamento também é descartada: reabrir não
    // encontra uma linha em edição (o rascunho do criar fica).
    if (!nextOpen) {
      setConfirmingDeleteId(null);
      setEditingId(null);
      clearMutationErrors();
    }
    onOpenChange(nextOpen);
  }

  function startEditing(category: GeneralTransactionCategory) {
    // O erro de uma ação anterior (renomear, criar, apagar) não fica na tela ao começar esta edição.
    clearMutationErrors();
    // O "Confirm?" armado numa linha não vale para a edição de outra.
    setConfirmingDeleteId(null);
    setEditingId(category.id);
    setEditNome(category.nome);
    setEditLimiteMensal(category.limite_mensal !== null ? String(category.limite_mensal) : "");
    setEditLimiteInvalido(false);
  }

  function handleSaveEdit() {
    if (editingId === null) return;
    updateMutation.mutate({
      general_transaction_category_id: editingId,
      nome: editNome,
      limite_mensal: editLimiteMensal !== "" ? Number(editLimiteMensal) : null,
    });
  }

  const categories = categoriesQuery.data ?? [];

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Manage categories</DialogTitle>
        </DialogHeader>

        <p className="text-sm text-muted-foreground">
          Cadastradas uma vez, escolhidas na hora de lançar receita/despesa. O limite mensal é
          opcional e recorrente (mesmo valor todo mês) — comparado contra a soma de despesas da
          categoria no mês atual.
        </p>
        {baseCurrency && (
          <p className="text-sm text-muted-foreground" data-testid="category-base-currency">
            Limits and spending are in {baseCurrency}. Expenses from accounts in other currencies are
            converted at the rate of their day.
            {missingFx > 0 &&
              ` ${missingFx} expense${missingFx === 1 ? " is" : "s are"} left out for lack of an exchange rate.`}
          </p>
        )}

        <form onSubmit={handleSubmit} className="flex items-end gap-4">
          <Field label="Name" className="flex-1">
            <Input
              required
              data-testid="category-name"
              placeholder="e.g.: Rent, Salary"
              value={nome}
              onChange={(e) => {
                // O erro do criar era sobre o nome que estava digitado.
                clearMutationErrors();
                setNome(e.currentTarget.value);
              }}
            />
          </Field>
          <Field label="Monthly limit (optional)">
            <Input
              type="number"
              step="any"
              placeholder="No limit"
              value={limiteMensal}
              onChange={(e) => {
                // O erro do criar some ao mexer no limite.
                clearMutationErrors();
                setLimiteMensal(e.currentTarget.value);
              }}
            />
          </Field>
          <Button
            type="submit"
            data-testid="category-add"
            disabled={createMutation.isPending}
            className="w-fit"
          >
            {createMutation.isPending ? "Adding..." : "Add"}
          </Button>
        </form>

        {createMutation.isError && (
          <p className="text-red-600" data-testid="category-create-error">
            {createMutation.error.message}
          </p>
        )}
        {updateMutation.isError && (
          <p className="text-red-600" data-testid="category-update-error">
            {updateMutation.error.message}
          </p>
        )}
        {categoriesQuery.isError && (
          <p className="text-red-600">{categoriesQuery.error.message}</p>
        )}

        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Name</TableHead>
              <TableHead>Limit</TableHead>
              <TableHead>Spent this month</TableHead>
              <TableHead>Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {categories.length === 0 && (
              <TableRow>
                <TableCell colSpan={4} className="text-center text-muted-foreground">
                  No category registered yet.
                </TableCell>
              </TableRow>
            )}
            {categories.map((category) => {
              const isConfirming = confirmingDeleteId === category.id;
              const isEditing = editingId === category.id;
              const isOverBudget =
                category.limite_mensal !== null && category.spent_this_month > category.limite_mensal;

              if (isEditing) {
                return (
                  <TableRow key={category.id}>
                    <TableCell>
                      <Input
                        data-testid="category-edit-name"
                        value={editNome}
                        onChange={(e) => setEditNome(e.currentTarget.value)}
                      />
                    </TableCell>
                    <TableCell>
                      <Input
                        type="number"
                        step="any"
                        placeholder="No limit"
                        value={editLimiteMensal}
                        // `onChange` do React só dispara quando `value` muda, e um texto inválido deixa `value` em ""
                        // (de "" para "e", ou de "1e400" para ""): só o evento `input` vê o `badInput` nesses casos.
                        onInput={(e) => setEditLimiteInvalido(e.currentTarget.validity.badInput)}
                        onChange={(e) => {
                          // O erro do editar some ao mexer no limite.
                          if (createMutation.isError) createMutation.reset();
                          setEditLimiteMensal(e.currentTarget.value);
                        }}
                      />
                    </TableCell>
                    <TableCell>{category.spent_this_month.toFixed(2)}</TableCell>
                    <TableCell className="flex gap-2">
                      <Button
                        size="sm"
                        data-testid="category-edit-save"
                        onClick={handleSaveEdit}
                        disabled={updateMutation.isPending || editLimiteInvalido}
                      >
                        Save
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        data-testid="category-edit-cancel"
                        onClick={() => {
                          clearMutationErrors();
                          setEditingId(null);
                        }}
                      >
                        Cancel
                      </Button>
                    </TableCell>
                  </TableRow>
                );
              }

              return (
                <Fragment key={category.id}>
                  <TableRow>
                    <TableCell>{category.nome}</TableCell>
                    <TableCell>
                      {category.limite_mensal !== null ? category.limite_mensal.toFixed(2) : "—"}
                    </TableCell>
                    <TableCell className={isOverBudget ? "text-red-600 font-medium" : undefined}>
                      {category.spent_this_month.toFixed(2)}
                    </TableCell>
                    <TableCell className="flex gap-2">
                      <Button
                        size="sm"
                        variant="outline"
                        data-testid={`category-row-edit-${category.nome}`}
                        onClick={() => startEditing(category)}
                      >
                        Edit
                      </Button>
                      <Button
                        variant={isConfirming ? "destructive" : "outline"}
                        size="sm"
                        data-testid={`category-row-delete-${category.nome}`}
                        onClick={() => handleDeleteClick(category.id)}
                      >
                        {isConfirming ? "Confirm?" : "Delete"}
                      </Button>
                      {isConfirming && (
                        <Button
                          variant="outline"
                          size="sm"
                          data-testid="category-delete-cancel"
                          onClick={() => {
                            clearMutationErrors();
                            setConfirmingDeleteId(null);
                          }}
                        >
                          Cancel
                        </Button>
                      )}
                    </TableCell>
                  </TableRow>
                  {/* O aviso fica na linha armada (não acima da tabela): com muitas categorias, a lista
                      rola e um aviso no topo ficaria fora da vista. Apagar é irreversível (sem desfazer). */}
                  {isConfirming && category.transaction_count > 0 && (
                    <TableRow>
                      <TableCell
                        colSpan={4}
                        className="whitespace-normal text-amber-600"
                        data-testid="category-delete-warning"
                      >
                        Deleting "{category.nome}" leaves {category.transaction_count}{" "}
                        {category.transaction_count === 1 ? "transaction" : "transactions"} without a
                        category.
                        {isTransferCostCategory(category.nome) &&
                          " Any transfer costs (IOF, fees) among them will also stop being editable."}{" "}
                        This can't be undone. Click Confirm? to proceed.
                      </TableCell>
                    </TableRow>
                  )}
                  {/* O erro do apagar também fica na linha armada: com a lista rolando, um erro no topo ficaria
                      fora da vista. A linha continua armada depois do erro (só um apagar com sucesso a desarma):
                      um novo Confirm? tenta de novo. Todo clique de apagar zera o erro antes, então ele é sempre
                      o da linha armada. */}
                  {isConfirming && deleteMutation.isError && (
                    <TableRow>
                      <TableCell
                        colSpan={4}
                        className="whitespace-normal text-red-600"
                        data-testid="category-delete-error"
                      >
                        {deleteMutation.error.message}
                      </TableCell>
                    </TableRow>
                  )}
                </Fragment>
              );
            })}
          </TableBody>
        </Table>
      </DialogContent>
    </Dialog>
  );
}

export default CategoryManagerDialog;
