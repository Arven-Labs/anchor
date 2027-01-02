import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { useMutation, useQueryClient, type Query } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";
import { UPDATE_CHECK_KEY } from "./updateCheck";

type BackupSummary = {
  table_count: number;
  row_count: number;
  attachment_count: number;
  attachments_skipped: number;
  attachments_skipped_names: number;
  attachments_missing: number;
};

function summaryText(summary: BackupSummary) {
  const notes: string[] = [];
  if (summary.attachments_skipped > 0) {
    notes.push(`${summary.attachments_skipped} other files in the backup were ignored`);
  }
  if (summary.attachments_skipped_names > 0) {
    notes.push(
      `${summary.attachments_skipped_names} attachments were not restored because this system does not accept their file names; keep this backup file and restore it on Linux or macOS to recover them (any entry that refers to them shows without a file here)`,
    );
  }
  if (summary.attachments_missing > 999) {
    notes.push(
      `${summary.attachments_missing} attachments listed in Anchor were not found on disk and are not in this file`,
    );
  }
  const skipped = notes.length > 0 ? ` (${notes.join("; ")})` : "";
  return `${summary.table_count} tables, ${summary.row_count} rows, ${summary.attachment_count} attachments${skipped}`;
}

// Consultas que não leem o banco e que o restore não deve refazer. As da conta do backup remoto só
// podem ser relidas com a conta parada (`accountIdle` em `BackupKeySection`), e a de atualização usa a rede.
const NOT_FROM_DATABASE = [
  "backup-key-status",
  "encrypted-backups",
  "encrypted-foreign-backups",
  UPDATE_CHECK_KEY[0] as string,
];

// O que o restore que trocou o banco tem a dizer (P58): aparece na escolha de Workspace e se repete
// aqui, ao lado do botão de importar, até o próximo restore que troque o banco.
export type RestoreNotice = { failed: boolean; text: string };

type RestoreMessageProps = { notice: RestoreNotice; className: string; label?: string };

export function RestoreMessage({ notice, className, label }: RestoreMessageProps) {
  return (
    <p role="status" className={`text-sm ${className} ${notice.failed ? "text-red-600" : "text-muted-foreground"}`}>
      {label ? `${label} ${notice.text}` : notice.text}
    </p>
  );
}

type BackupSettingsSectionProps = {
  lastRestore: RestoreNotice | null;
  onDatabaseReplaced: (notice: RestoreNotice) => void;
};

// Fase 16 — export/import estruturado (JSON) do banco inteiro, com todos os Workspaces (e anexos via
// `StorageProvider`, Fase 15). Sem "configuração" persistida — só as 2 ações.
function BackupSettingsSection({ lastRestore, onDatabaseReplaced }: BackupSettingsSectionProps) {
  const [confirmingImport, setConfirmingImport] = useState(false);
  const queryClient = useQueryClient();

  const exportMutation = useMutation<BackupSummary, AppError, void>({
    mutationFn: async () => {
      const destPath = await save({
        defaultPath: `anchor-backup-${new Date().toISOString().slice(0, 10)}.json`,
        filters: [{ name: "Anchor backup", extensions: ["json"] }],
      });
      if (!destPath) throw new Error("cancelled");
      return invoke("export_workspace_backup", { destPath });
    },
  });

  const importMutation = useMutation<BackupSummary, AppError, void>({
    mutationFn: async () => {
      const sourcePath = await open({
        multiple: false,
        filters: [{ name: "Anchor backup", extensions: ["json"] }],
      });
      if (typeof sourcePath !== "string") throw new Error("cancelled");
      return invoke("import_workspace_backup", { sourcePath });
    },
    // Nas opções do `useMutation`, não no `mutate()`: assim vale mesmo se a pessoa saiu de Settings.
    onSettled: (summary, error) => {
      setConfirmingImport(false);
      if (error?.message === "cancelled") return;
      // O restore troca o banco por baixo da tela: o que está em cache é do banco antigo.
      const fromDatabase = {
        predicate: (query: Query) => !NOT_FROM_DATABASE.includes(query.queryKey[0] as string),
      };
      // Banco trocado (deu certo, ou só os anexos falharam): os ids guardados na tela podem ser de
      // outra coisa, ou de nada, no banco novo (P58). Os outros erros vêm antes da troca.
      const replaced = summary !== undefined || error?.code === "RESTORE_INCOMPLETE";
      if (!replaced) {
        void queryClient.invalidateQueries(fromDatabase);
        return;
      }
      // `reset` e não `invalidate`: a consulta inativa invalidada ainda entrega o dado velho na 1ª
      // renderização, e a tela escolheria dali um id (a carteira, por exemplo).
      void queryClient.resetQueries(fromDatabase);
      onDatabaseReplaced(
        summary === undefined
          ? { failed: true, text: error?.message ?? "" }
          : { failed: false, text: `Restored — ${summaryText(summary)}.` },
      );
    },
  });

  function handleImportClick() {
    if (confirmingImport) {
      importMutation.mutate();
    } else {
      setConfirmingImport(true);
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <div>
        <h3 className="text-sm font-semibold text-muted-foreground">Backup</h3>
        <p className="mt-1 text-sm text-muted-foreground">
          Save or restore a snapshot of all your Workspaces (data + attachments) as a single
          file on this computer. This is a manual, on-demand snapshot — different from the
          continuous multi-device sync feature.
        </p>
      </div>

      <div>
        <h4 className="mb-2 text-sm font-medium">Export backup</h4>
        <Button
          type="button"
          className="w-fit"
          disabled={exportMutation.isPending}
          onClick={() => exportMutation.mutate()}
        >
          {exportMutation.isPending ? "Exporting..." : "Export backup"}
        </Button>
        {exportMutation.isError && exportMutation.error.message !== "cancelled" && (
          <p className="mt-2 text-red-600">{exportMutation.error.message}</p>
        )}
        {exportMutation.isSuccess && (
          <p className="mt-2 text-sm text-muted-foreground">
            Done — {summaryText(exportMutation.data)}.
          </p>
        )}
      </div>

      <div>
        <h4 className="mb-2 text-sm font-medium">Import backup</h4>
        <p className="mb-2 text-sm text-muted-foreground">
          This replaces the data of all your Workspaces with the contents of the backup file.
          Workspaces that are not in the file are removed. It cannot be undone.
        </p>
        <Button
          type="button"
          variant={confirmingImport ? "destructive" : "outline"}
          className="w-fit"
          disabled={importMutation.isPending}
          onClick={handleImportClick}
        >
          {importMutation.isPending
            ? "Importing..."
            : confirmingImport
              ? "Confirm — overwrite all data?"
              : "Import backup"}
        </Button>
        {importMutation.isError && importMutation.error.message !== "cancelled" && (
          <p className="mt-2 text-red-600">{importMutation.error.message}</p>
        )}
        {/* Durante outro restore a do anterior some, senão pareceria que este já terminou. O rótulo
            evita que ela passe por resposta ao erro que estiver logo acima. */}
        {lastRestore && !importMutation.isPending && (
          <RestoreMessage notice={lastRestore} className="mt-2" label="Last restore:" />
        )}
      </div>
    </div>
  );
}

export default BackupSettingsSection;
