import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import Field from "../components/Field";

// ADR 0012, P44 (f), PR B — a tela da chave do backup cifrado. P44 — PR 2 da ponta a ponta: com a
// chave configurada, a mesma seção faz backup, lista as versões e prepara o restore (que só é
// aplicado na próxima abertura, por `apply_pending_swap`). Os comandos já recusam tudo pelo backend
// e pelo módulo `backup`; aqui só se decide o texto pelo `code` (nunca pela `message`), se evita
// guardar a frase no cache do React Query (`gcTime: 0` e `reset()` depois de cada chamada) e se
// evita deixar o `Pending` no Rust quando a tela desmonta (limpeza com `ref`).
type KeyStatus = "ready" | "may_generate" | "must_type_phrase";
type BegunKey = { phrase: string; positions: number[] };
type KeyCommand =
  | "status"
  | "begin"
  | "confirm"
  | "cancel"
  | "restore"
  | "backup"
  | "list"
  | "restore_backup"
  | "pending"
  | "restart"
  | "config";
type BackupRunReport = {
  new_blobs: number;
  unchanged: boolean;
  skipped_attachments: number;
  skipped_reasons: string[];
};
type BackupVersion = {
  id: string;
  created_at: number;
  counter: number;
  has_database: boolean;
  is_tip: boolean;
};
type BackupList = { versions: BackupVersion[]; unreadable: number };
type RestorePrepared = {
  id: string;
  created_at: number;
  counter: number;
  files: number;
  skipped_attachments: number;
};
type BackupConfig = { type: "local"; store_dir: string };

function formatBackupDate(ms: number): string {
  return new Date(ms).toLocaleString();
}

function backupSummary(report: BackupRunReport): string {
  const base = report.unchanged
    ? "Nothing changed since the last backup."
    : "Backup complete — new encrypted data stored.";
  if (report.skipped_attachments === 0) return base;
  const count = report.skipped_attachments;
  const reasons = report.skipped_reasons.length > 0 ? ` (${report.skipped_reasons.join(", ")})` : "";
  return `${base} ${count} attachment ${count === 1 ? "file was" : "files were"} left out of the backup${reasons}.`;
}

function errorText(command: KeyCommand, error: AppError): string {
  switch (error.code) {
    case "MODULE_DISABLED":
      return "The Encrypted backup module is turned off. Turn it on in Settings → Modules.";
    case "BACKUP_KEY_KEYRING_UNAVAILABLE":
      return "Anchor could not read or write the system keyring. Unlock it or make sure a keyring service is running, then try again.";
    case "BACKUP_KEY_CORRUPT":
      return "The backup key stored in the system keyring is damaged and cannot be read.";
    case "BACKUP_KEY_STATE_UNREADABLE":
      return "Anchor could not inspect its data folder for backup state.";
    case "BACKUP_KEY_STORE_UNREADABLE":
      return "Anchor could not inspect this backup folder. Check that it exists and that you can read it.";
    case "BACKUP_KEY_STORE_NOT_ABSOLUTE":
      return "The backup folder must be a full path.";
    case "BACKUP_KEY_NOT_CONFIGURED":
      return "This computer has no backup key yet. Check the folder again to create a key or enter your recovery phrase.";
    case "BACKUP_KEY_ALREADY_CONFIGURED":
      if (command === "restore") return "This computer already has a backup key, so the phrase was not needed.";
      return "A backup key is already stored on this computer.";
    case "BACKUP_KEY_NOT_NEW_INSTALLATION":
      if (command === "confirm") {
        return "Anchor found backup state or backups in this folder, so it did not save the new key. Choose the folder with your backups and enter your recovery phrase.";
      }
      return "This computer already has backup state or backups in this folder. Choose the folder with your backups and enter your recovery phrase.";
    case "BACKUP_KEY_RANDOM":
      return "The system could not produce random bytes to create a key. Try again.";
    case "BACKUP_KEY_WRONG_PHRASE":
      return "That recovery phrase does not open the backups in this folder.";
    case "BACKUP_KEY_PHRASE":
      return "That is not a valid 24-word recovery phrase. Check the words and their order.";
    case "BACKUP_KEY_WRONG_WORDS":
      return "The words do not match the recovery phrase. Check them and try again.";
    case "BACKUP_KEY_NO_PENDING_KEY":
      return "There is no new backup key waiting for confirmation. Start again.";
    case "BACKUP_KEY_NO_BACKUPS_TO_CHECK":
      return "This folder has no backups to check the phrase against. Choose the folder where your backups are stored.";
    case "BACKUP_KEY_NOT_STORED":
      if (command === "confirm") return "The key was not saved. Start again to create a new key.";
      return "The backup key was not saved. Try again.";
    case "BACKUP_KEY_STORED_UNVERIFIED":
      return "The key was saved, but Anchor could not read it back. Keep your recovery phrase: the key may be stored.";
    case "BACKUP_STORE_NOT_ABSOLUTE":
      return "The backup folder must be a full path.";
    case "BACKUP_STORE_NOT_PLAIN":
      return "The backup folder path must not contain `..`.";
    case "BACKUP_STORE_OVERLAPS_DATA":
      return "The backup folder must not be inside, equal to, or contain Anchor's data folder or the live database. Choose another folder.";
    case "BACKUP_BUSY":
      return "Another backup or restore is already running. Wait for it to finish and try again.";
    case "BACKUP_DATABASE_TOO_LARGE":
      return "The database is larger than one backup file can hold.";
    case "BACKUP_DATABASE_COPY":
      return "Anchor could not copy the database for the backup. Try again.";
    case "BACKUP_DATABASE_CHANGED_DURING_BACKUP":
      return "The database changed while it was being backed up. Try again.";
    case "BACKUP_STORE_HAS_OTHER_BACKUPS":
      return "This folder already has backups from another computer or installation. Choose the folder this computer already backs up to; if this is the first backup, choose a new empty folder.";
    case "BACKUP_STORE_STATE_MISMATCH":
      return "This computer's backup state does not match the backups in this folder. Check that you chose the right folder.";
    case "BACKUP_DATA_FOLDER_UNREADABLE":
      return "Anchor could not read its data folder.";
    case "BACKUP_DATABASE_MISSING_FROM_BACKUP":
      return "The backup did not include the database copy. Try again.";
    case "BACKUP_STORE":
      return "Anchor could not use the backup folder or its backup state. Check the folder and the Anchor data folder.";
    case "BACKUP_NO_BACKUP":
      return "This folder has no backups yet.";
    case "BACKUP_BACKUPS_UNREADABLE":
      return "Some backups in this folder could not be read with the key on this computer.";
    case "BACKUP_SEVERAL_TIPS":
      return "This folder has more than one latest backup. Choose a version in the list.";
    case "BACKUP_UNKNOWN_VERSION":
      return "That backup version is not in this folder anymore.";
    case "BACKUP_WITHOUT_DATABASE":
      return "That backup does not include a database and cannot be restored.";
    case "BACKUP_HAS_UNKNOWN_FILES":
      return "That backup contains files this version of Anchor does not know. Update Anchor and try again.";
    case "BACKUP_TARGET_NOT_EMPTY":
    case "BACKUP_TARGET_NOT_WRITABLE":
    case "BACKUP_TARGET_INSIDE_STORE":
    case "BACKUP_TARGET_NOT_ABSOLUTE":
    case "BACKUP_TARGET_NOT_PLAIN":
      return "Anchor could not prepare the restore folder.";
    case "BACKUP_DAMAGED":
      return "The backup data is damaged or missing from the folder.";
    case "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION":
      return "This folder has backups from a different key or a newer version of Anchor.";
    case "BACKUP_NOT_THE_ACCEPTED_BACKUP":
      return "This backup is not part of the one this computer accepted.";
    case "BACKUP_TARGET_BUSY":
      return "Another restore is already using this folder.";
    case "BACKUP_STATE_UNREADABLE":
      return "Anchor could not read its backup state file.";
    case "BACKUP_SWAP_PENDING":
      return "A restore is already waiting for Anchor to restart. Restart Anchor to finish it.";
    case "BACKUP_RESTORED_DATABASE_INVALID":
      return "The database in this backup is damaged or is not an Anchor database.";
    case "BACKUP_RESTORED_DATABASE_TOO_NEW":
      return "The database in this backup was made by a newer version of Anchor. Update Anchor and try again.";
    case "BACKUP_SWAP_MARKER_UNREADABLE":
      return "Anchor could not read the pending restore. Do not close Anchor; the pending restore files must be repaired first.";
    case "BACKUP_SWAP_APPLY_FAILED":
      if (command === "restart") {
        return "Anchor could not verify the pending restore. Do not close Anchor; the pending restore files are invalid or were changed.";
      }
      return "Anchor could not prepare the restore. Check the backup folder and try again.";
    case "BACKUP_NO_PENDING_RESTORE":
      return "There is no restore waiting to be applied.";
    case "BACKUP_CONFIG_UNAVAILABLE":
      return "Anchor could not read or save the backup folder setting. Check that its data folder is readable and writable, then try again.";
    default:
      if (
        command === "backup" ||
        command === "list" ||
        command === "restore_backup" ||
        command === "pending" ||
        command === "restart" ||
        command === "config"
      ) {
        return "Anchor could not finish the backup step. Try again.";
      }
      return "Anchor could not finish the backup key step. Try again.";
  }
}

function asAppError(error: unknown): AppError {
  if (typeof error === "object" && error !== null) {
    const code = (error as { code?: unknown }).code;
    const message = (error as { message?: unknown }).message;
    if (typeof code === "string" && typeof message === "string") return { code, message };
  }
  return { code: "", message: "" };
}

function BackupKeySection() {
  const queryClient = useQueryClient();
  const [folderInput, setFolderInput] = useState("");
  const [chosenFolder, setChosenFolder] = useState<string | null>(null);
  const [isNewFolder, setIsNewFolder] = useState(false);
  const [begun, setBegun] = useState<BegunKey | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [answers, setAnswers] = useState(["", "", ""]);
  const [phraseInput, setPhraseInput] = useState("");
  const [actionError, setActionError] = useState<string | null>(null);
  const [clearing, setClearing] = useState(false);
  const [backupReport, setBackupReport] = useState<BackupRunReport | null>(null);
  const [selectedRestore, setSelectedRestore] = useState<BackupVersion | null>(null);
  const [restorePrepared, setRestorePrepared] = useState<RestorePrepared | null>(null);
  const [restarting, setRestarting] = useState(false);
  const pendingRef = useRef(false);
  const aliveRef = useRef(true);
  const folderEditedRef = useRef(false);

  // Ao desmontar com uma frase pendente, descarta o `Pending` no Rust. `catch` silencioso: com o
  // módulo desligado o `cancel` é recusado (limite registrado no PENDING/P44 f) e a tela já sumiu.
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (pendingRef.current) void invoke("cancel_backup_key").catch(() => {});
    };
  }, []);

  // A pasta salva em data_dir (ADR 0013 §4) volta preenchida e já selecionada ao montar a seção.
  // `refetchOnWindowFocus: false` para o refetch não sobrescrever o que a pessoa está digitando.
  const configQuery = useQuery<BackupConfig | null, AppError>({
    queryKey: ["backup-config"],
    queryFn: () => invoke("get_backup_config"),
    retry: false,
    refetchOnWindowFocus: false,
  });
  useEffect(() => {
    if (folderEditedRef.current || !configQuery.isSuccess) return;
    const saved = configQuery.data;
    if (saved === null) {
      // um refetch devolveu "sem config" (arquivo apagado): não deixa a pasta do cache stale na tela
      setFolderInput("");
      setChosenFolder(null);
      return;
    }
    if (saved.type !== "local") return;
    setFolderInput(saved.store_dir);
    setChosenFolder(saved.store_dir);
  }, [configQuery.isSuccess, configQuery.data]);

  const statusQuery = useQuery<KeyStatus, AppError>({
    queryKey: ["backup-key-status", chosenFolder],
    queryFn: () => invoke("backup_key_status", { storeDir: chosenFolder as string }),
    enabled: chosenFolder !== null,
    retry: false,
  });

  // A troca preparada é da instalação, não da pasta escolhida: a checagem roda ao montar e é
  // refeita depois de restaurar (ou de erro que possa ser `SwapPending`). Um erro aqui é mostrado
  // e não deixa a tela fingir que não há troca pendente.
  const pendingQuery = useQuery<boolean, AppError>({
    queryKey: ["encrypted-restore-pending"],
    queryFn: () => invoke("encrypted_restore_pending"),
    retry: false,
  });
  const pendingResolved = pendingQuery.isSuccess && pendingQuery.data === false;
  const restorePending = pendingQuery.isSuccess && pendingQuery.data === true;
  const ready = statusQuery.isSuccess && statusQuery.data === "ready";

  const listQuery = useQuery<BackupList, AppError>({
    queryKey: ["encrypted-backups", chosenFolder],
    queryFn: () => invoke("list_encrypted_backups", { storeDir: chosenFolder as string }),
    enabled: chosenFolder !== null && ready && pendingResolved,
    retry: false,
  });

  const beginMutation = useMutation<BegunKey, AppError, string>({
    mutationFn: (storeDir) => invoke("begin_backup_key", { storeDir }),
    gcTime: 0,
  });
  const confirmMutation = useMutation<void, AppError, string[]>({
    mutationFn: (given) => invoke("confirm_backup_key", { answers: given }),
    gcTime: 0,
  });
  const cancelMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("cancel_backup_key"),
    gcTime: 0,
  });
  const restoreMutation = useMutation<void, AppError, { storeDir: string; phrase: string }>({
    mutationFn: ({ storeDir, phrase }) => invoke("restore_backup_key", { storeDir, phrase }),
    gcTime: 0,
  });
  const backupMutation = useMutation<BackupRunReport, AppError, string>({
    mutationFn: (storeDir) => invoke("run_encrypted_backup", { storeDir }),
    gcTime: 0,
  });
  const restoreBackupMutation = useMutation<RestorePrepared, AppError, { storeDir: string; id: string }>({
    mutationFn: ({ storeDir, id }) => invoke("restore_encrypted_backup", { storeDir, id }),
    gcTime: 0,
  });
  const restartMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("restart_after_restore"),
    gcTime: 0,
  });
  const saveFolderMutation = useMutation<void, AppError, string>({
    mutationFn: (storeDir) => invoke("save_backup_folder", { storeDir }),
  });

  // Se a lista falhar porque a chave sumiu do keyring, o status `ready` estava velho: refaz para a
  // tela oferecer criar chave / digitar frase em vez de insistir em "Back up now".
  useEffect(() => {
    if (!listQuery.isError || chosenFolder === null) return;
    const code = asAppError(listQuery.error).code;
    if (
      code === "BACKUP_KEY_NOT_CONFIGURED" ||
      code === "BACKUP_KEY_CORRUPT" ||
      code === "BACKUP_KEY_KEYRING_UNAVAILABLE"
    ) {
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status", chosenFolder] });
    }
  }, [listQuery.isError, listQuery.error, chosenFolder, queryClient]);

  function clearFlow() {
    pendingRef.current = false;
    setBegun(null);
    setConfirming(false);
    setAnswers(["", "", ""]);
    setPhraseInput("");
    setIsNewFolder(false);
    setActionError(null);
  }

  function chooseFolder(folder: string | null) {
    clearFlow();
    setBackupReport(null);
    setSelectedRestore(null);
    setRestorePrepared(null);
    setChosenFolder(folder);
    void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
  }

  async function applyFolder(folderValue: string) {
    const folder = folderValue.trim();
    if (folder === "") return;
    folderEditedRef.current = true;
    setActionError(null);
    try {
      await saveFolderMutation.mutateAsync(folder);
      setFolderInput(folder);
      chooseFolder(folder);
      // Refaz a leitura do arquivo: num arquivo corrompido regular o save acabou de substituí-lo,
      // e a query de erro precisa passar a verde.
      void queryClient.invalidateQueries({ queryKey: ["backup-config"] });
    } catch (error) {
      setActionError(errorText("config", asAppError(error)));
    } finally {
      saveFolderMutation.reset();
    }
  }

  async function chooseFromDialog() {
    try {
      const picked = await open({ directory: true, multiple: false });
      if (typeof picked === "string") {
        setFolderInput(picked);
        await applyFolder(picked);
      }
    } catch {
      setActionError("Anchor could not open the folder picker. Type the folder path instead.");
    }
  }

  async function handleBegin() {
    if (chosenFolder === null) return;
    setActionError(null);
    try {
      const data = await beginMutation.mutateAsync(chosenFolder);
      if (!aliveRef.current) {
        void invoke("cancel_backup_key").catch(() => {});
        return;
      }
      pendingRef.current = true;
      setBegun(data);
      setConfirming(false);
      setAnswers(["", "", ""]);
    } catch (error) {
      if (!aliveRef.current) return;
      const keyError = asAppError(error);
      setActionError(errorText("begin", keyError));
      if (
        keyError.code === "BACKUP_KEY_ALREADY_CONFIGURED" ||
        keyError.code === "BACKUP_KEY_NOT_NEW_INSTALLATION"
      ) {
        void statusQuery.refetch();
      }
    } finally {
      beginMutation.reset();
    }
  }

  async function handleConfirm() {
    if (begun === null) return;
    setActionError(null);
    try {
      await confirmMutation.mutateAsync(answers);
      pendingRef.current = false;
      setBegun(null);
      setConfirming(false);
      setAnswers(["", "", ""]);
    } catch (error) {
      const keyError = asAppError(error);
      setActionError(errorText("confirm", keyError));
      // Só `WrongWords` mantém o `Pending` no Rust. Uma falha pode vir antes de `KeyFlow::confirm`
      // (módulo desligado, pasta de dados, pânico no worker): nesse caso o `Pending` ainda vive, então
      // o cancel é tentado antes de sair da etapa (com o módulo desligado ele é recusado, limite do PENDING).
      if (keyError.code !== "BACKUP_KEY_WRONG_WORDS") {
        setClearing(true);
        try {
          await invoke("cancel_backup_key");
        } catch {
          // limite registrado: com o módulo desligado o Pending fica até o app fechar
        } finally {
          setClearing(false);
        }
        pendingRef.current = false;
        setBegun(null);
        setConfirming(false);
        setAnswers(["", "", ""]);
      }
    } finally {
      confirmMutation.reset();
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status", chosenFolder] });
    }
  }

  async function handleCancel() {
    setActionError(null);
    try {
      await cancelMutation.mutateAsync(undefined);
      pendingRef.current = false;
      setBegun(null);
      setConfirming(false);
      setAnswers(["", "", ""]);
      setIsNewFolder(false);
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status", chosenFolder] });
    } catch (error) {
      setActionError(errorText("cancel", asAppError(error)));
    } finally {
      cancelMutation.reset();
    }
  }

  async function handleRestore() {
    if (chosenFolder === null) return;
    setActionError(null);
    const phrase = phraseInput;
    try {
      await restoreMutation.mutateAsync({ storeDir: chosenFolder, phrase });
      setPhraseInput("");
    } catch (error) {
      const keyError = asAppError(error);
      setActionError(errorText("restore", keyError));
      // Só erro de digitação da frase justifica mantê-la no campo; os demais limpam o texto digitado.
      if (
        keyError.code !== "BACKUP_KEY_WRONG_PHRASE" &&
        keyError.code !== "BACKUP_KEY_PHRASE"
      ) {
        setPhraseInput("");
      }
    } finally {
      restoreMutation.reset();
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status", chosenFolder] });
    }
  }

  function refetchStatusIfKeyLost(code: string) {
    if (
      code === "BACKUP_KEY_NOT_CONFIGURED" ||
      code === "BACKUP_KEY_CORRUPT" ||
      code === "BACKUP_KEY_KEYRING_UNAVAILABLE"
    ) {
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status", chosenFolder] });
    }
  }

  async function handleBackup() {
    if (chosenFolder === null) return;
    setActionError(null);
    setSelectedRestore(null);
    try {
      const report = await backupMutation.mutateAsync(chosenFolder);
      if (!aliveRef.current) return;
      setBackupReport(report);
      void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      if (!aliveRef.current) return;
      const backupError = asAppError(error);
      setActionError(errorText("backup", backupError));
      refetchStatusIfKeyLost(backupError.code);
      if (
        backupError.code === "BACKUP_SWAP_PENDING" ||
        backupError.code === "BACKUP_SWAP_MARKER_UNREADABLE"
      ) {
        void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
      }
    } finally {
      backupMutation.reset();
    }
  }

  async function handleRestoreBackup() {
    if (chosenFolder === null || selectedRestore === null) return;
    setActionError(null);
    try {
      const report = await restoreBackupMutation.mutateAsync({
        storeDir: chosenFolder,
        id: selectedRestore.id,
      });
      if (!aliveRef.current) return;
      setRestorePrepared(report);
      setSelectedRestore(null);
      setBackupReport(null);
      void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
      void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      if (!aliveRef.current) return;
      const restoreError = asAppError(error);
      setActionError(errorText("restore_backup", restoreError));
      refetchStatusIfKeyLost(restoreError.code);
      if (restoreError.code === "BACKUP_UNKNOWN_VERSION") {
        setSelectedRestore(null);
        void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
      }
      void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
    } finally {
      restoreBackupMutation.reset();
    }
  }

  // O comando chamado no worker do Tauri só volta em erro: com sucesso o processo reinicia e a
  // promise não resolve. Por isso a tela entra em "Restarting..." no clique e não espera a resposta
  // para mudar de estado (só um `reject` reabilita o botão e mostra o erro).
  function handleRestart() {
    if (restarting || restartMutation.isPending) return;
    setActionError(null);
    setRestarting(true);
    void restartMutation
      .mutateAsync(undefined)
      .then(() => {
        if (aliveRef.current) setRestarting(false);
      })
      .catch((error) => {
        if (!aliveRef.current) return;
        setRestarting(false);
        setActionError(errorText("restart", asAppError(error)));
        void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
      })
      .finally(() => {
        restartMutation.reset();
      });
  }

  function refreshStatus() {
    setActionError(null);
    if (chosenFolder !== null) void statusQuery.refetch();
    void pendingQuery.refetch();
    void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
  }

  const shownError =
    actionError ??
    (configQuery.isError ? errorText("config", asAppError(configQuery.error)) : null) ??
    (pendingQuery.isError ? errorText("pending", asAppError(pendingQuery.error)) : null) ??
    (statusQuery.isError ? errorText("status", asAppError(statusQuery.error)) : null) ??
    (ready && listQuery.isError ? errorText("list", asAppError(listQuery.error)) : null);

  return (
    <div className="flex flex-col gap-4" data-testid="backup-key-section">
      <div>
        <h3 className="text-sm font-semibold text-muted-foreground">Encrypted backup</h3>
        <p className="mt-1 text-sm text-muted-foreground">
          The key and recovery phrase that protect your encrypted backups. Keep your recovery phrase
          offline: it is the only copy.
        </p>
      </div>

      {restorePending && (
        <div className="flex flex-col gap-3 rounded-md border p-3" data-testid="backup-restart-prompt">
          <p className="text-sm">
            {restorePrepared
              ? `The backup from ${formatBackupDate(restorePrepared.created_at)} is ready. Restart Anchor to finish restoring it. If you close Anchor without restarting, the restore will be applied the next time you open it. Changes you make before then will be lost.`
              : "A restore is ready to finish. Restart Anchor to apply it. If you close Anchor without restarting, the restore will be applied the next time you open it. Changes you make before then will be lost."}
          </p>
          <Button
            type="button"
            className="w-fit"
            data-testid="backup-restart-now"
            disabled={restarting || restartMutation.isPending}
            onClick={handleRestart}
          >
            {restarting || restartMutation.isPending ? "Restarting..." : "Restart Anchor"}
          </Button>
        </div>
      )}

      {!restorePending && begun === null && (
        <Field label="Backup folder">
          <div className="flex flex-col gap-2 sm:flex-row">
            <Input
              data-testid="backup-key-folder"
              value={folderInput}
              onChange={(event) => {
                folderEditedRef.current = true;
                setFolderInput(event.target.value);
              }}
              placeholder="/path/to/backup-folder"
              autoComplete="off"
              spellCheck={false}
              autoCorrect="off"
              disabled={restoreBackupMutation.isPending || saveFolderMutation.isPending}
            />
            <Button
              type="button"
              variant="outline"
              data-testid="backup-key-choose-folder"
              disabled={
                beginMutation.isPending ||
                restoreBackupMutation.isPending ||
                saveFolderMutation.isPending
              }
              onClick={() => void chooseFromDialog()}
            >
              Choose folder...
            </Button>
            <Button
              type="button"
              variant="outline"
              data-testid="backup-key-use-folder"
              disabled={
                folderInput.trim() === "" ||
                restoreBackupMutation.isPending ||
                saveFolderMutation.isPending
              }
              onClick={() => void applyFolder(folderInput)}
            >
              Use this folder
            </Button>
          </div>
        </Field>
      )}

      {shownError && (
        <p className="text-red-600" data-testid="backup-key-error">
          {shownError}
        </p>
      )}

      {!restorePending && (begun !== null ? (
        confirming ? (
          <div className="flex flex-col gap-3" data-testid="backup-key-confirm-step">
            <p className="text-sm">
              Enter the words at these positions to confirm you wrote the phrase down:
            </p>
            <div className="grid grid-cols-3 gap-3">
              {begun.positions.map((position, index) => (
                <Field key={position} label={`Word ${position}`}>
                  <Input
                    data-testid={`backup-key-answer-${position}`}
                    value={answers[index] ?? ""}
                    onChange={(event) =>
                      setAnswers((current) =>
                        current.map((value, at) => (at === index ? event.target.value : value)),
                      )
                    }
                    autoComplete="off"
                    spellCheck={false}
                    autoCorrect="off"
                    autoCapitalize="none"
                  />
                </Field>
              ))}
            </div>
            <div className="flex gap-2">
              <Button
                type="button"
                data-testid="backup-key-confirm-submit"
                disabled={confirmMutation.isPending || cancelMutation.isPending || clearing}
                onClick={() => void handleConfirm()}
              >
                {confirmMutation.isPending ? "Confirming..." : "Confirm"}
              </Button>
              <Button
                type="button"
                variant="outline"
                data-testid="backup-key-cancel"
                disabled={confirmMutation.isPending || cancelMutation.isPending || clearing}
                onClick={() => void handleCancel()}
              >
                Cancel
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-col gap-3" data-testid="backup-key-phrase-step">
            <h4 className="text-sm font-medium">Your recovery phrase</h4>
            <p className="text-sm text-muted-foreground">
              Write these 24 words down, in order, and keep them somewhere safe. They are the only
              way to open your encrypted backups on another computer. Anyone with these words can
              read your backups; if you lose them, Anchor cannot recover your backups.
            </p>
            <ol
              className="grid list-inside list-decimal grid-cols-4 gap-x-4 gap-y-1 rounded-md border p-3 font-mono text-sm"
              data-testid="backup-key-phrase"
            >
              {begun.phrase.split(/\s+/).map((word, index) => (
                <li key={index}>{word}</li>
              ))}
            </ol>
            <div className="flex gap-2">
              <Button
                type="button"
                data-testid="backup-key-wrote-phrase"
                disabled={cancelMutation.isPending}
                onClick={() => {
                  setActionError(null);
                  setConfirming(true);
                  setAnswers(["", "", ""]);
                }}
              >
                I wrote it down
              </Button>
              <Button
                type="button"
                variant="outline"
                data-testid="backup-key-cancel"
                disabled={cancelMutation.isPending}
                onClick={() => void handleCancel()}
              >
                Cancel
              </Button>
            </div>
          </div>
        )
      ) : chosenFolder === null ? (
        <p className="text-sm text-muted-foreground">
          Choose the folder where your encrypted backups will be stored.
        </p>
      ) : statusQuery.isPending ? (
        <p className="text-sm text-muted-foreground">Checking the folder...</p>
      ) : statusQuery.isSuccess ? (
        <div className="flex flex-col gap-3">
          {statusQuery.data === "ready" && (
            <>
              <p className="text-sm" data-testid="backup-key-ready">
                Your backup key is stored on this computer.
              </p>
              {pendingResolved && (
              <div className="flex flex-col gap-3 border-t pt-4" data-testid="encrypted-backup-actions">
                <div>
                  <h4 className="text-sm font-medium">Back up now</h4>
                  <p className="mt-1 text-sm text-muted-foreground">
                    Save an encrypted copy of your database and attachment folders to the backup
                    folder above.
                  </p>
                </div>
                <Button
                  type="button"
                  className="w-fit"
                  data-testid="backup-now"
                  disabled={
                    backupMutation.isPending ||
                    restoreBackupMutation.isPending ||
                    !pendingResolved ||
                    selectedRestore !== null
                  }
                  onClick={() => void handleBackup()}
                >
                  {backupMutation.isPending ? "Backing up..." : "Back up now"}
                </Button>
                {backupReport && (
                  <p className="text-sm text-muted-foreground" data-testid="backup-report">
                    {backupSummary(backupReport)}
                  </p>
                )}
                {selectedRestore !== null ? (
                  <div className="flex flex-col gap-3 rounded-md border p-3" data-testid="backup-restore-confirm">
                    <p className="text-sm">
                      {`Restore the backup from ${formatBackupDate(selectedRestore.created_at)}? This replaces all current data and attachments in Anchor. Anchor will restart to apply it. If you close Anchor before restarting, the restore will be applied the next time you open it. Changes you make before then will be lost.`}
                    </p>
                    <div className="flex gap-2">
                      <Button
                        type="button"
                        data-testid="backup-restore-confirm-submit"
                        disabled={restoreBackupMutation.isPending || !pendingResolved}
                        onClick={() => void handleRestoreBackup()}
                      >
                        {restoreBackupMutation.isPending ? "Preparing restore..." : "Restore and continue"}
                      </Button>
                      <Button
                        type="button"
                        variant="outline"
                        data-testid="backup-restore-cancel"
                        disabled={restoreBackupMutation.isPending}
                        onClick={() => setSelectedRestore(null)}
                      >
                        Cancel
                      </Button>
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-col gap-2">
                    <h4 className="text-sm font-medium">Backup versions</h4>
                    {listQuery.isPending ? (
                      <p className="text-sm text-muted-foreground">Loading backups...</p>
                    ) : listQuery.isSuccess ? (
                      <>
                        {listQuery.data.unreadable > 0 && (
                          <p className="text-sm text-amber-600" data-testid="backup-unreadable-warning">
                            {`${listQuery.data.unreadable} backup${listQuery.data.unreadable === 1 ? "" : "s"} could not be read with the key on this computer.`}
                          </p>
                        )}
                        {listQuery.data.versions.length === 0 ? (
                          <p className="text-sm text-muted-foreground" data-testid="backup-empty">
                            No backups in this folder yet.
                          </p>
                        ) : (
                          <ul className="flex flex-col gap-2">
                            {listQuery.data.versions.map((version) => (
                              <li
                                key={version.id}
                                className="flex items-center justify-between gap-3 rounded-md border px-3 py-2 text-sm"
                                data-testid="backup-version-row"
                              >
                                <span>
                                  {`${formatBackupDate(version.created_at)} (#${version.counter})${version.is_tip ? " (latest)" : ""}`}
                                </span>
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  data-testid="backup-version-restore"
                                  disabled={backupMutation.isPending || restoreBackupMutation.isPending}
                                  onClick={() => {
                                    setActionError(null);
                                    setSelectedRestore(version);
                                  }}
                                >
                                  Restore...
                                </Button>
                              </li>
                            ))}
                          </ul>
                        )}
                      </>
                    ) : null}
                  </div>
                )}
              </div>
              )}
            </>
          )}
          {statusQuery.data === "may_generate" && (
            <>
              <p className="text-sm text-muted-foreground">
                This folder has no backup key yet. Create one now and Anchor will show your 24-word
                recovery phrase once.
              </p>
              <label className="flex items-center gap-2 text-sm">
                <input
                  type="checkbox"
                  data-testid="backup-key-new-folder"
                  checked={isNewFolder}
                  disabled={beginMutation.isPending}
                  onChange={(event) => setIsNewFolder(event.target.checked)}
                />
                This is a new folder: it does not hold backups from another computer yet.
              </label>
              <Button
                type="button"
                className="w-fit"
                data-testid="backup-key-create"
                disabled={!isNewFolder || beginMutation.isPending}
                onClick={() => void handleBegin()}
              >
                {beginMutation.isPending ? "Creating..." : "Create backup key"}
              </Button>
            </>
          )}
          {statusQuery.data === "must_type_phrase" && (
            <>
              <p className="text-sm text-muted-foreground">
                This computer does not have the backup key yet. Choose the folder with your backups
                and enter your 24-word recovery phrase.
              </p>
              <Field label="Recovery phrase">
                <Textarea
                  data-testid="backup-key-restore-phrase"
                  value={phraseInput}
                  onChange={(event) => setPhraseInput(event.target.value)}
                  rows={3}
                  placeholder="word1 word2 ... word24"
                  autoComplete="off"
                  spellCheck={false}
                  autoCorrect="off"
                  autoCapitalize="none"
                />
              </Field>
              <Button
                type="button"
                className="w-fit"
                data-testid="backup-key-restore-submit"
                disabled={restoreMutation.isPending || phraseInput.trim() === ""}
                onClick={() => void handleRestore()}
              >
                {restoreMutation.isPending ? "Checking..." : "Use recovery phrase"}
              </Button>
            </>
          )}
        </div>
      ) : null)}

      {begun === null && (chosenFolder !== null || pendingQuery.isError) && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="w-fit"
          data-testid="backup-key-refresh"
          disabled={statusQuery.isFetching || pendingQuery.isFetching}
          onClick={refreshStatus}
        >
          Check folder again
        </Button>
      )}
    </div>
  );
}

export default BackupKeySection;
