import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";

export type ForeignBackupFile = { epoch: number; id: string };

type Props = {
  destination: "local" | "remote";
  storeDir: string | null;
  destinationKey: string;
  busy: boolean;
  // Quando a lista travou pela última vez, e se ela ou o status ainda não se resolveram.
  listFailedAt: number;
  waiting: boolean;
  onIgnore: (files: ForeignBackupFile[]) => Promise<void>;
  onPendingCount: (count: number | null) => void;
  describeError: (error: AppError) => string;
};

// Textos decididos pelo dono em 2026-12-27.
function warningText(count: number, destination: Props["destination"]): string {
  const where = destination === "local" ? "in this folder" : "on the Anchor backup service";
  const writer = destination === "local" ? "writing to this folder" : "writing there";
  return `Anchor found ${count} file(s) ${where} marked as made with a newer backup key than this computer has. A newer version of Anchor or someone else ${writer} could cause this. Backup and restore are blocked while they are there. If you use a newer Anchor on another computer, update this one instead of ignoring them.`;
}

// P44 (k1): os arquivos que travam a lista, o backup e a restauração. Ignorar não apaga nada e o
// app não tem como desfazer, por isso a confirmação envia exatamente a lista que ela mostrou.
function ForeignBackupsPanel({
  destination,
  storeDir,
  destinationKey,
  busy,
  listFailedAt,
  waiting,
  onIgnore,
  onPendingCount,
  describeError,
}: Props) {
  const [shown, setShown] = useState<ForeignBackupFile[] | null>(null);
  // Os comandos remotos dividem um portão que não espera (`BACKUP_ACCOUNT_BUSY`): esta leitura só
  // parte depois das outras, com a lista em erro, e por isso fica fora da chave dela.
  const query = useQuery<ForeignBackupFile[], AppError>({
    queryKey: ["encrypted-foreign-backups", destinationKey, listFailedAt],
    queryFn: () =>
      destination === "local"
        ? invoke("list_foreign_encrypted_backups", { storeDir })
        : invoke("list_foreign_encrypted_backups_remote"),
    enabled: !waiting,
    placeholderData: keepPreviousData,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });

  useEffect(() => {
    onPendingCount(query.isSuccess ? query.data.length : null);
  }, [query.isSuccess, query.data, query.dataUpdatedAt, onPendingCount]);
  useEffect(() => () => onPendingCount(null), [onPendingCount]);

  if (query.isError) {
    return (
      <p className="text-red-600" data-testid="backup-foreign-error">
        {describeError(query.error)}
      </p>
    );
  }
  if (!query.isSuccess) return null;
  // Ignorar com uma leitura em voo bateria no portão. "Cancel" não espera por ela.
  const reading = waiting || query.isFetching;

  async function ignore(files: ForeignBackupFile[]) {
    await onIgnore(files);
    setShown(null);
  }

  return (
    <div data-testid="backup-foreign" data-files={query.data.length}>
      {query.data.length > 0 && (
        <div className="flex flex-col gap-3 rounded-md border p-3">
          <p className="text-sm text-amber-600" data-testid="backup-foreign-warning">
            {warningText(query.data.length, destination)}
          </p>
          {shown === null ? (
            <Button
              type="button"
              variant="outline"
              className="w-fit"
              data-testid="backup-foreign-ignore"
              disabled={busy || reading}
              onClick={() => setShown(query.data)}
            >
              Ignore these files...
            </Button>
          ) : (
            <div className="flex flex-col gap-3" data-testid="backup-foreign-confirm">
              <p className="text-sm" data-testid="backup-foreign-confirm-text">
                {`Ignore ${shown.length} file(s)? Nothing is deleted, but you cannot undo this in Anchor.`}
              </p>
              <div className="flex gap-2">
                <Button
                  type="button"
                  data-testid="backup-foreign-confirm-submit"
                  disabled={busy || reading}
                  onClick={() => void ignore(shown)}
                >
                  Ignore
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  data-testid="backup-foreign-cancel"
                  disabled={busy}
                  onClick={() => setShown(null)}
                >
                  Cancel
                </Button>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

export default ForeignBackupsPanel;
