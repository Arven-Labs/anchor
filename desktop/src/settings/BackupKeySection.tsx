import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useIsFetching, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import Field from "../components/Field";
import ForeignBackupsPanel, { type ForeignBackupFile } from "./ForeignBackupsPanel";

// ADR 0012/0013, P44 — a tela do backup cifrado nos dois destinos: a pasta local (como desde
// o PR B) e o serviço Anchor (comandos remotos de conta, chave e dados). Com a chave configurada,
// a mesma seção faz backup, lista as versões e prepara o restore (aplicado na próxima abertura por
// `apply_pending_swap`). Os comandos já recusam tudo pelo backend e pelo módulo `backup`; aqui só
// se decide o texto pelo `code` (nunca pela `message`) e pelo destino, se evita guardar a frase no
// cache do React Query (`gcTime: 0` e `reset()` depois de cada chamada) e se evita deixar o
// `Pending` no Rust quando a tela desmonta (limpeza com `ref`). Um destino por instalação: trocar
// local→remoto avisa que os backups locais não são copiados; remoto→local exige desconectar.
type KeyStatus = "ready" | "may_generate" | "must_type_phrase";
type BegunKey = { phrase: string; positions: number[] };
type Destination = "local" | "remote";
type KeyTarget = { destination: Destination; storeDir: string | null };
type KeyCommand =
  | "status"
  | "begin"
  | "confirm"
  | "cancel"
  | "restore"
  | "backup"
  | "list"
  | "restore_backup"
  | "list_foreign"
  | "ignore_foreign"
  | "pending"
  | "restart"
  | "config"
  | "account"
  | "connect"
  | "cancel_login"
  | "disconnect";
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
type BackupConfig =
  | { type: "local"; store_dir: string }
  | { type: "remote"; account_id: string };
type DisconnectView = { revoked: boolean };
type IgnoreOutcome = { ignored: number; blocking: number };
// O envio, a restauração ou a conferência da frase remotos em curso (`remote_backup_progress`) e
// como terminou o que se pediu para cancelar (`cancel_remote_backup`).
type RemoteOperation = {
  id: number;
  kind: "backup" | "restore" | "phrase_check" | "service_check";
  transferred: number;
  checked: number;
  cancelling: boolean;
};
type CancelOutcome =
  | { outcome: "completed" }
  | { outcome: "cancelled" }
  | { outcome: "failed"; error: unknown };

const BACKUP_CANCELLED_TEXT =
  "Backup cancelled. No new version was saved. Files already uploaded may still use storage space on the service.";
const RESTORE_CANCELLED_TEXT = "Restore cancelled. Nothing on this computer was changed.";
const PHRASE_CHECK_CANCELLED_TEXT =
  "Recovery phrase check cancelled. The key was not saved.";
const SERVICE_CHECK_CANCELLED_TEXT =
  "Backup service check cancelled. Nothing was changed.";

function progressText(operation: RemoteOperation): string {
  if (operation.kind === "service_check") {
    return "Checking the Anchor backup service...";
  }
  if (operation.kind === "phrase_check") {
    const backups = operation.checked === 1 ? "backup" : "backups";
    return `${operation.checked} ${backups} checked so far.`;
  }
  const files = operation.transferred === 1 ? "file" : "files";
  const moved = operation.kind === "backup" ? "uploaded" : "downloaded";
  return `${operation.transferred} ${files} ${moved} so far.`;
}

function cancelledNotice(kind: RemoteOperation["kind"]): string {
  if (kind === "backup") return BACKUP_CANCELLED_TEXT;
  if (kind === "restore") return RESTORE_CANCELLED_TEXT;
  if (kind === "service_check") return SERVICE_CHECK_CANCELLED_TEXT;
  return PHRASE_CHECK_CANCELLED_TEXT;
}

function cancelCommand(kind: RemoteOperation["kind"]): KeyCommand {
  if (kind === "backup") return "backup";
  if (kind === "restore") return "restore_backup";
  if (kind === "service_check") return "status";
  return "restore";
}

// Textos decididos pelo dono em 2026-12-24 (opção A nas 3 redações).
const REMOTE_SWITCH_WARNING =
  "Your current backups are stored in the local folder and are not copied to the Anchor backup service. They stay in that folder, and new backups go to the Anchor backup service only.";
const DISCONNECT_CONFIRM =
  "Disconnect the Anchor backup service? This removes the connection from this computer; backups already on the service are not deleted.";
const DISCONNECT_NOT_REVOKED =
  "Anchor could not tell the backup service to cancel this sign-in. It stays active there until it expires by disuse.";
const LOCAL_NEEDS_DISCONNECT =
  "Disconnect the Anchor backup service before choosing a local backup folder.";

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

function ignoreNoticeText(outcome: IgnoreOutcome, blocking: number): string {
  const base = `Ignored ${outcome.ignored} file(s).`;
  return blocking > 0
    ? `${base} ${blocking} file(s) still block backup and restore.`
    : base;
}

function errorText(command: KeyCommand, error: AppError, destination: Destination): string {
  const remote = destination === "remote";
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
    case "BACKUP_KEY_REMOTE_UNREADABLE":
      return "Anchor could not check the backups stored on the Anchor service, so nothing was saved. This does not say whether your recovery phrase is right. You can try again later.";
    case "BACKUP_KEY_REMOTE_BACKUP_MISSING":
      return "The Anchor service lists a backup that it could not return, so Anchor cannot check your recovery phrase against it. Nothing was saved. You can try again later.";
    case "BACKUP_KEY_STORE_NOT_ABSOLUTE":
      return "The backup folder must be a full path.";
    case "BACKUP_KEY_NOT_CONFIGURED":
      return remote
        ? "This computer has no backup key yet. Check the backup service again to create a key or enter your recovery phrase."
        : "This computer has no backup key yet. Check the folder again to create a key or enter your recovery phrase.";
    case "BACKUP_KEY_ALREADY_CONFIGURED":
      if (command === "restore") return "This computer already has a backup key, so the phrase was not needed.";
      return "A backup key is already stored on this computer.";
    case "BACKUP_KEY_NOT_NEW_INSTALLATION":
      if (remote) {
        if (command === "confirm") {
          return "Anchor found backup state or backups in your Anchor account, so it did not save the new key. Enter your recovery phrase instead.";
        }
        return "This computer already has backup state or backups in your Anchor account. Enter your recovery phrase instead.";
      }
      if (command === "confirm") {
        return "Anchor found backup state or backups in this folder, so it did not save the new key. Choose the folder with your backups and enter your recovery phrase.";
      }
      return "This computer already has backup state or backups in this folder. Choose the folder with your backups and enter your recovery phrase.";
    case "BACKUP_KEY_RANDOM":
      return "The system could not produce random bytes to create a key. Try again.";
    case "BACKUP_KEY_WRONG_PHRASE":
      return remote
        ? "That recovery phrase does not open the backups in your Anchor account."
        : "That recovery phrase does not open the backups in this folder.";
    case "BACKUP_KEY_PHRASE":
      return "That is not a valid 24-word recovery phrase. Check the words and their order.";
    case "BACKUP_KEY_WRONG_WORDS":
      return "The words do not match the recovery phrase. Check them and try again.";
    case "BACKUP_KEY_NO_PENDING_KEY":
      return "There is no new backup key waiting for confirmation. Start again.";
    case "BACKUP_KEY_NO_BACKUPS_TO_CHECK":
      return remote
        ? "The Anchor backup service has no backups to check your recovery phrase against. Nothing was saved."
        : "This folder has no backups to check the phrase against. Choose the folder where your backups are stored.";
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
      return remote
        ? "The Anchor backup service has backups from another computer or installation. Check that you connected the right Anchor account."
        : "This folder already has backups from another computer or installation. Choose the folder this computer already backs up to; if this is the first backup, choose a new empty folder.";
    case "BACKUP_STORE_STATE_MISMATCH":
      return remote
        ? "This computer's backup state does not match the backups on the Anchor backup service. Check that you connected the right Anchor account."
        : "This computer's backup state does not match the backups in this folder. Check that you chose the right folder.";
    case "BACKUP_DATA_FOLDER_UNREADABLE":
      return "Anchor could not read its data folder.";
    case "BACKUP_DATABASE_MISSING_FROM_BACKUP":
      return "The backup did not include the database copy. Try again.";
    case "BACKUP_STORE":
      return remote
        ? "Anchor could not use the Anchor backup service or its backup state. Try again."
        : "Anchor could not use the backup folder or its backup state. Check the folder and the Anchor data folder.";
    case "BACKUP_NO_BACKUP":
      return remote ? "The Anchor backup service has no backups yet." : "This folder has no backups yet.";
    case "BACKUP_BACKUPS_UNREADABLE":
      return remote
        ? "Some backups on the Anchor backup service could not be read with the key on this computer."
        : "Some backups in this folder could not be read with the key on this computer.";
    case "BACKUP_SEVERAL_TIPS":
      return remote
        ? "The Anchor backup service has more than one latest backup. Choose a version in the list."
        : "This folder has more than one latest backup. Choose a version in the list.";
    case "BACKUP_UNKNOWN_VERSION":
      return remote
        ? "That backup version is not on the Anchor backup service anymore."
        : "That backup version is not in this folder anymore.";
    case "BACKUP_WITHOUT_DATABASE":
      return "That backup does not include a database and cannot be restored.";
    case "BACKUP_HAS_UNKNOWN_FILES":
      return "That backup contains files this version of Anchor does not know. Update Anchor and try again.";
    case "BACKUP_TARGET_NOT_EMPTY":
    case "BACKUP_TARGET_NOT_WRITABLE":
    case "BACKUP_TARGET_INSIDE_STORE":
    case "BACKUP_TARGET_NOT_ABSOLUTE":
    case "BACKUP_TARGET_NOT_PLAIN":
      return remote
        ? "Anchor could not prepare the restore in its data folder. Check that the data folder is writable and try again."
        : "Anchor could not prepare the restore folder.";
    case "BACKUP_DAMAGED":
      return remote
        ? "The backup data is damaged or missing from the Anchor backup service."
        : "The backup data is damaged or missing from the folder.";
    case "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION":
      return remote
        ? "The Anchor backup service has backups from a different key or a newer version of Anchor."
        : "This folder has backups from a different key or a newer version of Anchor.";
    case "BACKUP_NOT_THE_ACCEPTED_BACKUP":
      return "This backup is not part of the one this computer accepted.";
    case "BACKUP_TARGET_BUSY":
      return remote
        ? "Another restore is already using Anchor's restore folder. Try again."
        : "Another restore is already using this folder.";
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
      return remote
        ? "Anchor could not prepare the restore. Try again."
        : "Anchor could not prepare the restore. Check the backup folder and try again.";
    case "BACKUP_NO_PENDING_RESTORE":
      return "There is no restore waiting to be applied.";
    case "BACKUP_CONFIG_UNAVAILABLE":
      return "Anchor could not read or save the backup settings. Check that its data folder is readable and writable, then try again.";
    case "BACKUP_STORE_QUOTA_EXCEEDED":
      return "The backup did not fit in the Anchor backup service storage quota. Nothing was deleted.";
    case "BACKUP_STORE_ACCESS_DENIED":
      return "The Anchor backup service refused access for this account. The account may not be able to save backups, or the connection may need attention.";
    case "BACKUP_STORE_SECURE_CONNECTION_REFUSED":
      return "Anchor could not establish a secure connection to the Anchor backup service. Check the system date and time and your network, then try again.";
    case "BACKUP_STORE_SERVICE_UNAVAILABLE":
      return "The Anchor backup service is not available right now. Try again later.";
    case "BACKUP_STORE_OBJECT_TOO_LARGE":
      return "The Anchor backup service refused part of the backup as too large. Nothing was deleted.";
    case "BACKUP_STORE_EXCHANGE_INVALID":
      return "The Anchor backup service sent an unexpected response or refused part of the backup. Nothing was deleted.";
    case "BACKUP_REMOTE_CONNECTED":
      return LOCAL_NEEDS_DISCONNECT;
    case "BACKUP_REMOTE_CONFIG_INVALID":
      return "Anchor is not connected to the backup service, or its connection could not be configured. Connect your Anchor account if needed and try again.";
    case "BACKUP_DEVICE_ID_UNAVAILABLE":
      return "Anchor could not read or save the backup device registration. Check that Anchor's data folder is writable, then try again. If the account is connected, disconnect and connect it again; if it keeps failing and the item named `anchor-backup-device.json` exists in Anchor's data folder, remove it and try again.";
    case "BACKUP_ACCOUNT_BUSY":
      return "Another backup account action is already running. Wait for it to finish and try again.";
    case "BACKUP_ACCOUNT_BROWSER":
      return "Anchor could not open your browser for the Anchor account sign-in.";
    case "BACKUP_ACCOUNT_LISTENER":
      return "Anchor could not listen for the sign-in return on this computer. Try again.";
    case "BACKUP_ACCOUNT_TIMED_OUT":
      return "The browser sign-in was not completed in time. The connection was not saved. Try again.";
    case "BACKUP_ACCOUNT_CANCELLED":
      return "The browser sign-in was cancelled. The connection was not saved.";
    case "BACKUP_ACCOUNT_DENIED":
      return "The backup service sign-in was denied, or this account cannot use the backup service.";
    case "BACKUP_ACCOUNT_REJECTED":
      return "The backup service portal rejected the sign-in. The connection was not saved. Try again later.";
    case "BACKUP_ACCOUNT_MISMATCH":
      return "The account approved in the browser is not the account connected on this computer. The connection was not changed.";
    case "BACKUP_ACCOUNT_KEYRING_UNAVAILABLE":
      return "Anchor could not read or write the system keyring for the backup account. Unlock it or make sure a keyring service is running, then try again.";
    case "BACKUP_ACCOUNT_SERVICE_UNAVAILABLE":
      return "The backup account sign-in service is not available right now. Try again later.";
    case "BACKUP_ACCOUNT_EXCHANGE_INVALID":
      return "The backup account sign-in exchange was invalid or refused. The connection was not saved. Try again later.";
    default:
      if (
        command === "backup" ||
        command === "list" ||
        command === "restore_backup" ||
        command === "list_foreign" ||
        command === "ignore_foreign" ||
        command === "pending" ||
        command === "restart" ||
        command === "config"
      ) {
        return "Anchor could not finish the backup step. Try again.";
      }
      if (
        command === "account" ||
        command === "connect" ||
        command === "cancel_login" ||
        command === "disconnect"
      ) {
        return "Anchor could not finish the backup account step. Try again.";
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
  const [destination, setDestination] = useState<Destination>("local");
  const [showRemoteSwitchWarning, setShowRemoteSwitchWarning] = useState(false);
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
  const [confirmingDisconnect, setConfirmingDisconnect] = useState(false);
  const [disconnectNotice, setDisconnectNotice] = useState<string | null>(null);
  const [ignoreOutcome, setIgnoreOutcome] = useState<IgnoreOutcome | null>(null);
  const [foreignPending, setForeignPending] = useState<number | null>(null);
  const [checkingDestination, setCheckingDestination] = useState(false);
  // Destino cuja lista está travada por arquivos mais novos (guardado para não piscar na releitura).
  const [blockedDestination, setBlockedDestination] = useState<string | null>(null);
  const pendingRef = useRef(false);
  const aliveRef = useRef(true);
  const folderEditedRef = useRef(false);
  const destinationKeyRef = useRef("");

  // Ao desmontar com uma frase pendente, descarta o `Pending` no Rust. `catch` silencioso: com o
  // módulo desligado o `cancel` é recusado (limite registrado no PENDING/P44 f) e a tela já sumiu.
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (pendingRef.current) void invoke("cancel_backup_key").catch(() => {});
    };
  }, []);

  // A config salva em data_dir (ADR 0013 §4) volta preenchida e já selecionada ao montar a seção:
  // o destino remoto escolhe a conta; a pasta local vai ao campo. `refetchOnWindowFocus: false`
  // para o refetch não sobrescrever o que a pessoa está digitando.
  const configQuery = useQuery<BackupConfig | null, AppError>({
    queryKey: ["backup-config"],
    queryFn: () => invoke("get_backup_config"),
    retry: false,
    refetchOnWindowFocus: false,
  });
  useEffect(() => {
    if (!configQuery.isSuccess) return;
    const saved = configQuery.data;
    if (saved !== null && saved.type === "remote") {
      setDestination("remote");
      return;
    }
    if (saved === null) {
      // um refetch devolveu "sem config" (arquivo apagado/desconectado): não deixa a pasta do
      // cache stale na tela, mesmo que a pessoa tenha editado o campo antes
      setFolderInput("");
      setChosenFolder(null);
      return;
    }
    if (saved.type !== "local") return;
    setDestination("local");
    if (folderEditedRef.current) return;
    setFolderInput(saved.store_dir);
    setChosenFolder(saved.store_dir);
  }, [configQuery.isSuccess, configQuery.data]);

  const loadedConfig: BackupConfig | null = configQuery.isSuccess ? (configQuery.data ?? null) : null;
  const remoteConfig =
    loadedConfig !== null && loadedConfig.type === "remote" ? loadedConfig : null;
  const activeDestination: Destination = remoteConfig !== null ? "remote" : destination;
  const remoteConnected = remoteConfig !== null;
  const connectedAccount = remoteConfig !== null ? remoteConfig.account_id : null;
  const hasTarget =
    activeDestination === "local" ? chosenFolder !== null : remoteConnected;

  function accountIdle(): boolean {
    return (
      queryClient.isMutating() === 0 &&
      queryClient.isFetching({ queryKey: ["encrypted-backups"] }) === 0 &&
      queryClient.isFetching({ queryKey: ["encrypted-foreign-backups"] }) === 0
    );
  }

  const statusQuery = useQuery<KeyStatus, AppError>({
    queryKey: [
      "backup-key-status",
      activeDestination,
      activeDestination === "local" ? chosenFolder : null,
    ],
    queryFn: () =>
      activeDestination === "local"
        ? invoke("backup_key_status", { storeDir: chosenFolder as string })
        : invoke("backup_key_status_remote"),
    enabled: hasTarget,
    // No remoto, reler com outro comando da conta em voo responde "ocupado" e derruba a seção.
    // Uma sonda de status cancelada não é relida sozinha (foco, reconexão ou remontagem): só o
    // botão "Check service again" começa outra sonda.
    refetchOnWindowFocus: (query) =>
      activeDestination === "local" ||
      (accountIdle() && asAppError(query.state.error).code !== "BACKUP_CANCELLED"),
    refetchOnReconnect: (query) =>
      activeDestination === "local" ||
      (accountIdle() && asAppError(query.state.error).code !== "BACKUP_CANCELLED"),
    refetchOnMount: (query) =>
      activeDestination === "local" || asAppError(query.state.error).code !== "BACKUP_CANCELLED",
    retry: false,
  });

  // A troca preparada é da instalação, não do destino escolhido: a checagem roda ao montar e é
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
    queryKey: [
      "encrypted-backups",
      activeDestination,
      activeDestination === "local" ? chosenFolder : null,
    ],
    queryFn: () =>
      activeDestination === "local"
        ? invoke("list_encrypted_backups", { storeDir: chosenFolder as string })
        : invoke("list_encrypted_backups_remote"),
    // No remoto, status e lista disputam o portão da conta: a lista parte depois do status, e
    // não reage sozinha ao foco (o status reage, e ao terminar ela é relida).
    enabled:
      hasTarget &&
      ready &&
      pendingResolved &&
      !(activeDestination === "remote" && statusQuery.isFetching),
    refetchOnWindowFocus: activeDestination === "local",
    refetchOnReconnect: activeDestination === "local",
    retry: false,
  });

  const beginMutation = useMutation<BegunKey, AppError, KeyTarget>({
    mutationFn: (target) =>
      target.destination === "local"
        ? invoke("begin_backup_key", { storeDir: target.storeDir })
        : invoke("begin_backup_key_remote"),
    gcTime: 0,
  });
  const confirmMutation = useMutation<void, AppError, { target: KeyTarget; answers: string[] }>({
    mutationFn: ({ target, answers: given }) =>
      target.destination === "local"
        ? invoke("confirm_backup_key", { answers: given })
        : invoke("confirm_backup_key_remote", { answers: given }),
    gcTime: 0,
  });
  const cancelMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("cancel_backup_key"),
    gcTime: 0,
  });
  const restoreMutation = useMutation<
    void,
    AppError,
    { destination: Destination; storeDir: string | null; phrase: string }
  >({
    mutationFn: (target) =>
      target.destination === "local"
        ? invoke("restore_backup_key", { storeDir: target.storeDir, phrase: target.phrase })
        : invoke("restore_backup_key_remote", { phrase: target.phrase }),
    gcTime: 0,
  });
  const backupMutation = useMutation<BackupRunReport, AppError, KeyTarget>({
    mutationFn: (target) =>
      target.destination === "local"
        ? invoke("run_encrypted_backup", { storeDir: target.storeDir })
        : invoke("run_encrypted_backup_remote"),
    gcTime: 0,
  });
  const restoreBackupMutation = useMutation<
    RestorePrepared,
    AppError,
    { destination: Destination; storeDir: string | null; id: string }
  >({
    mutationFn: (target) =>
      target.destination === "local"
        ? invoke("restore_encrypted_backup", { storeDir: target.storeDir, id: target.id })
        : invoke("restore_encrypted_backup_remote", { id: target.id }),
    gcTime: 0,
  });
  const cancelRunMutation = useMutation<CancelOutcome | null, AppError, number>({
    mutationFn: (id) => invoke("cancel_remote_backup", { id }),
    gcTime: 0,
  });
  // A operação continua no Rust se a pessoa sai da tela: quem diz que há uma é o backend. A
  // consulta corre enquanto uma mutação/cancelamento daqui está em voo ou a última leitura
  // mostrou operação.
  const startingHere =
    statusQuery.isFetching ||
    beginMutation.isPending ||
    confirmMutation.isPending ||
    cancelRunMutation.isPending ||
    backupMutation.isPending ||
    restoreBackupMutation.isPending ||
    restoreMutation.isPending;
  const progressQuery = useQuery<RemoteOperation | null, AppError>({
    queryKey: ["remote-backup-progress"],
    queryFn: () => invoke("remote_backup_progress"),
    enabled: activeDestination === "remote" && remoteConnected,
    refetchInterval: (query) => (startingHere || query.state.data ? 1000 : false),
    retry: false,
    gcTime: 0,
  });
  const remoteOperation =
    activeDestination === "remote" ? (progressQuery.data ?? null) : null;
  const [cancelNotice, setCancelNotice] = useState<string | null>(null);
  // A única releitura do fim de uma operação remota. Uma de cada vez, porque status e lista disputam
  // o portão da conta, e sem abandonar uma leitura em voo (o comando abandonado segue no portão). O
  // status que ficar em erro é lido mais uma vez; a lista costuma estar desabilitada enquanto o
  // status roda, e quem a relê é a consulta ao ser reabilitada.
  async function rereadAfterRun() {
    const keep = { cancelRefetch: false };
    const failed = (query: { state: { status: string } }) => query.state.status === "error";
    void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
    for (const queryKey of [["backup-key-status"], ["encrypted-backups"]]) {
      await queryClient.invalidateQueries({ queryKey }, keep);
      await queryClient.refetchQueries({ queryKey, predicate: failed }, keep);
    }
  }

  // Cada operação é encerrada uma vez: pelo handler que a começou (`settleRemoteRun`) ou, para quem
  // não a começou nesta montagem, quando o progresso volta a `null`.
  const seenOperationRef = useRef<number | null>(null);
  const seenOperationKindRef = useRef<RemoteOperation["kind"] | null>(null);
  const settledOperationRef = useRef<number | null>(null);
  // Sondas de status/begin/confirm canceladas: não podem disparar uma nova leitura do status
  // (que já começaria outra sonda de até 60 s); quem cancelou trata o aviso.
  const cancelledProbeRef = useRef<number | null>(null);
  useEffect(() => {
    if (remoteOperation !== null) {
      if (remoteOperation.id !== settledOperationRef.current) {
        seenOperationRef.current = remoteOperation.id;
        seenOperationKindRef.current = remoteOperation.kind;
      }
      return;
    }
    if (seenOperationRef.current === null || startingHere) return;
    const endedId = seenOperationRef.current;
    const endedKind = seenOperationKindRef.current;
    settledOperationRef.current = endedId;
    seenOperationRef.current = null;
    seenOperationKindRef.current = null;
    if (endedKind === "service_check") {
      // Quem começou a sonda (statusQuery/begin/confirm) trata o próprio resultado; só relê o
      // status quando a tela voltou com "conta ocupada" e a sonda terminou sem cancelamento.
      if (
        cancelledProbeRef.current !== endedId &&
        statusQuery.isError &&
        asAppError(statusQuery.error).code === "BACKUP_ACCOUNT_BUSY"
      ) {
        void rereadAfterRun();
      }
      return;
    }
    void rereadAfterRun();
  }, [remoteOperation, startingHere, statusQuery.isError, statusQuery.error]);

  // O fim de um envio ou restauração começado aqui: tira o contador sem esperar a próxima consulta.
  function settleRemoteRun() {
    settledOperationRef.current = seenOperationRef.current;
    seenOperationRef.current = null;
    void progressQuery.refetch();
    void rereadAfterRun();
  }

  // Quem pediu para cancelar e saiu da tela volta a esperar o desfecho: o pedido é o mesmo.
  const cancelledIdRef = useRef<number | null>(null);
  useEffect(() => {
    if (remoteOperation?.cancelling && cancelledIdRef.current !== remoteOperation.id) {
      void handleCancelRemote(remoteOperation);
    }
  }, [remoteOperation]);

  async function handleCancelRemote(operation: RemoteOperation) {
    cancelledIdRef.current = operation.id;
    // Marca o pedido já no clique: o progresso pode virar `null` antes de o cancelamento responder.
    if (operation.kind === "service_check") cancelledProbeRef.current = operation.id;
    setActionError(null);
    try {
      const result = await cancelRunMutation.mutateAsync(operation.id);
      if (!aliveRef.current) return;
      if (result?.outcome === "cancelled") {
        setCancelNotice(cancelledNotice(operation.kind));
      } else {
        // A sonda já passou do ponto sem volta (ou o cancelamento falhou): o comando trata o
        // próprio resultado e o efeito de fim pode reler o status se ele ficou em "ocupado".
        if (operation.kind === "service_check" && cancelledProbeRef.current === operation.id) {
          cancelledProbeRef.current = null;
        }
        if (result?.outcome === "failed") {
          setActionError(
            (previous) => previous ?? errorText(cancelCommand(operation.kind), asAppError(result.error), "remote"),
          );
        }
      }
    } catch (error) {
      if (!aliveRef.current) return;
      if (operation.kind === "service_check" && cancelledProbeRef.current === operation.id) {
        cancelledProbeRef.current = null;
      }
      setActionError(
        (previous) => previous ?? errorText(cancelCommand(operation.kind), asAppError(error), "remote"),
      );
    } finally {
      cancelRunMutation.reset();
      void progressQuery.refetch();
    }
  }

  const restartMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("restart_after_restore"),
    gcTime: 0,
  });
  const saveFolderMutation = useMutation<void, AppError, string>({
    mutationFn: (storeDir) => invoke("save_backup_folder", { storeDir }),
  });
  const connectMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("connect_backup_account"),
    gcTime: 0,
  });
  const cancelLoginMutation = useMutation<void, AppError, void>({
    mutationFn: () => invoke("cancel_backup_login"),
    gcTime: 0,
  });
  const disconnectMutation = useMutation<DisconnectView, AppError, void>({
    mutationFn: () => invoke("disconnect_backup_account"),
    gcTime: 0,
  });
  const ignoreMutation = useMutation<IgnoreOutcome, AppError, KeyTarget & { files: ForeignBackupFile[] }>({
    mutationFn: ({ destination: where, storeDir, files }) =>
      where === "local"
        ? invoke("ignore_foreign_encrypted_backups", { storeDir, files })
        : invoke("ignore_foreign_encrypted_backups_remote", { files }),
    gcTime: 0,
  });

  const busyDestination =
    connectMutation.isPending ||
    cancelLoginMutation.isPending ||
    disconnectMutation.isPending ||
    saveFolderMutation.isPending ||
    beginMutation.isPending ||
    backupMutation.isPending ||
    restoreBackupMutation.isPending ||
    restoreMutation.isPending ||
    remoteOperation !== null ||
    ignoreMutation.isPending ||
    checkingDestination;

  const destinationKey = JSON.stringify([
    activeDestination,
    activeDestination === "local" ? chosenFolder : connectedAccount,
  ]);
  useEffect(() => {
    destinationKeyRef.current = destinationKey;
    setIgnoreOutcome(null);
    setForeignPending(null);
  }, [destinationKey]);
  const foreignFetching = useIsFetching({ queryKey: ["encrypted-foreign-backups"] });
  const remoteReading =
    activeDestination === "remote" && (listQuery.isFetching || foreignFetching > 0);
  const listBlocked = blockedDestination === destinationKey;
  useEffect(() => {
    if (listQuery.isSuccess) {
      setBlockedDestination(null);
    } else if (listQuery.isError) {
      const code = asAppError(listQuery.error).code;
      // "ocupado" não diz nada sobre a loja: não abre nem fecha o aviso.
      if (code !== "BACKUP_ACCOUNT_BUSY") {
        setBlockedDestination(code === "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION" ? destinationKey : null);
      }
    }
  }, [listQuery.isSuccess, listQuery.isError, listQuery.error, destinationKey]);
  // O aviso substitui o erro de uma ação anterior (o do backup manda conferir a pasta).
  useEffect(() => {
    if (listBlocked) setActionError(null);
  }, [listBlocked]);

  // Se a lista falhar porque a chave sumiu do keyring, o status `ready` estava velho: refaz para a
  // tela oferecer criar chave / digitar frase em vez de insistir em "Back up now".
  // Uma vez só por destino, até a lista voltar: a lista é relida quando o status termina, e um
  // keyring que responde a um e recusa o outro faria os dois se relerem sem fim.
  const statusRereadFor = useRef<string | null>(null);
  useEffect(() => {
    if (listQuery.isSuccess) statusRereadFor.current = null;
    if (!listQuery.isError || statusRereadFor.current === destinationKey) return;
    const code = asAppError(listQuery.error).code;
    if (
      code === "BACKUP_KEY_NOT_CONFIGURED" ||
      code === "BACKUP_KEY_CORRUPT" ||
      code === "BACKUP_KEY_KEYRING_UNAVAILABLE"
    ) {
      statusRereadFor.current = destinationKey;
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    }
  }, [listQuery.isSuccess, listQuery.isError, listQuery.error, destinationKey, queryClient]);

  function currentTarget(): KeyTarget | null {
    if (activeDestination === "local") {
      return chosenFolder === null ? null : { destination: "local", storeDir: chosenFolder };
    }
    return remoteConnected ? { destination: "remote", storeDir: null } : null;
  }

  // Erro de troca preparada (`SwapPending`) deixa o prompt de reinício como saída: relê o
  // marcador para o botão "Restart Anchor" aparecer mesmo se a última leitura foi antes dele.
  function invalidatePendingIfSwap(error: AppError) {
    if (error.code === "BACKUP_SWAP_PENDING" || error.code === "BACKUP_SWAP_MARKER_UNREADABLE") {
      void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
    }
  }

  // Limpa o estado do fluxo de frase/restore ao trocar de destino (a troca só é oferecida com
  // `begun === null`): uma frase digitada no local não reaparece no remoto. `pendingRef` não é
  // tocado aqui: quem o solta é confirmar/cancelar/desmontar.
  function clearIgnoreNotice() {
    setIgnoreOutcome(null);
    setForeignPending(null);
  }

  function resetDestinationFlow() {
    setPhraseInput("");
    setConfirming(false);
    setAnswers(["", "", ""]);
    setIsNewFolder(false);
    setSelectedRestore(null);
    setRestorePrepared(null);
    setBackupReport(null);
    setCancelNotice(null);
    clearIgnoreNotice();
  }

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
    clearIgnoreNotice();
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
      const folderError = asAppError(error);
      setActionError(errorText("config", folderError, "local"));
      invalidatePendingIfSwap(folderError);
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

  async function selectDestination(next: Destination) {
    if (checkingDestination || next === activeDestination) return;
    setActionError(null);
    setDisconnectNotice(null);
    clearIgnoreNotice();
    setConfirmingDisconnect(false);
    if (next === "remote") {
      // Não decide o aviso sobre cache stale (ex.: refetch ainda em voo depois de salvar a pasta):
      // com a config carregando/refazendo, espera a leitura fresca e só então avisa ou troca.
      let saved = configQuery.isSuccess ? configQuery.data ?? null : null;
      if (!configQuery.isSuccess || configQuery.isFetching) {
        setCheckingDestination(true);
        try {
          const fresh = await configQuery.refetch({ cancelRefetch: false });
          if (!aliveRef.current || !fresh.isSuccess) return;
          saved = fresh.data ?? null;
        } finally {
          setCheckingDestination(false);
        }
      }
      if (saved !== null && saved.type === "local") {
        setShowRemoteSwitchWarning(true);
        return;
      }
      setShowRemoteSwitchWarning(false);
      resetDestinationFlow();
      setDestination("remote");
      return;
    }
    // local: o botão fica desabilitado enquanto há conta remota conectada
    setShowRemoteSwitchWarning(false);
    resetDestinationFlow();
    setDestination("local");
  }

  function continueToRemote() {
    setShowRemoteSwitchWarning(false);
    resetDestinationFlow();
    setDestination("remote");
  }

  async function handleConnect() {
    setActionError(null);
    setDisconnectNotice(null);
    clearIgnoreNotice();
    try {
      await connectMutation.mutateAsync(undefined);
      void queryClient.invalidateQueries({ queryKey: ["backup-config"] });
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
      void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      const connectError = asAppError(error);
      setActionError(errorText("connect", connectError, "remote"));
      invalidatePendingIfSwap(connectError);
    } finally {
      connectMutation.reset();
    }
  }

  async function handleCancelLogin() {
    setActionError(null);
    clearIgnoreNotice();
    try {
      await cancelLoginMutation.mutateAsync(undefined);
    } catch (error) {
      setActionError(errorText("cancel_login", asAppError(error), "remote"));
    } finally {
      cancelLoginMutation.reset();
    }
  }

  async function handleDisconnect() {
    setActionError(null);
    setDisconnectNotice(null);
    clearIgnoreNotice();
    try {
      const outcome = await disconnectMutation.mutateAsync(undefined);
      pendingRef.current = false;
      setBegun(null);
      setConfirming(false);
      setAnswers(["", "", ""]);
      setPhraseInput("");
      setIsNewFolder(false);
      setBackupReport(null);
      setSelectedRestore(null);
      setRestorePrepared(null);
      setConfirmingDisconnect(false);
      setCancelNotice(null);
      if (!outcome.revoked) setDisconnectNotice(DISCONNECT_NOT_REVOKED);
      void queryClient.invalidateQueries({ queryKey: ["backup-config"] });
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
      void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      setConfirmingDisconnect(false);
      setActionError(errorText("disconnect", asAppError(error), "remote"));
      // Uma falha no meio da desconexão pode ter apagado a credencial e deixado a config: relê a
      // config e o status para a tela não continuar afirmando um estado velho.
      void queryClient.invalidateQueries({ queryKey: ["backup-config"] });
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    } finally {
      disconnectMutation.reset();
    }
  }

  async function handleBegin() {
    const target = currentTarget();
    if (target === null) return;
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    try {
      const data = await beginMutation.mutateAsync(target);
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
      if (target.destination === "remote" && keyError.code === "BACKUP_CANCELLED") {
        setCancelNotice(SERVICE_CHECK_CANCELLED_TEXT);
        return;
      }
      setActionError(errorText("begin", keyError, target.destination));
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
    const target = currentTarget();
    if (target === null) return;
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    let probeCancelled = false;
    try {
      await confirmMutation.mutateAsync({ target, answers });
      pendingRef.current = false;
      setBegun(null);
      setConfirming(false);
      setAnswers(["", "", ""]);
    } catch (error) {
      const keyError = asAppError(error);
      if (target.destination === "remote" && keyError.code === "BACKUP_CANCELLED") {
        // A sonda foi cancelada: o `Pending` continua no Rust e a etapa fica para tentar de novo.
        probeCancelled = true;
        setCancelNotice(SERVICE_CHECK_CANCELLED_TEXT);
        return;
      }
      setActionError(errorText("confirm", keyError, target.destination));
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
      if (!probeCancelled) void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    }
  }

  async function handleCancel() {
    setActionError(null);
    clearIgnoreNotice();
    try {
      await cancelMutation.mutateAsync(undefined);
      pendingRef.current = false;
      setBegun(null);
      setConfirming(false);
      setAnswers(["", "", ""]);
      setIsNewFolder(false);
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    } catch (error) {
      setActionError(errorText("cancel", asAppError(error), activeDestination));
    } finally {
      cancelMutation.reset();
    }
  }

  async function handleRestore() {
    const target = currentTarget();
    if (target === null) return;
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    const local = target.destination === "local";
    let refusedBusy = false;
    const phrase = phraseInput;
    try {
      await restoreMutation.mutateAsync({
        destination: target.destination,
        storeDir: target.storeDir,
        phrase,
      });
      setPhraseInput("");
    } catch (error) {
      if (!aliveRef.current) return;
      const keyError = asAppError(error);
      refusedBusy = keyError.code === "BACKUP_ACCOUNT_BUSY";
      if (!local && keyError.code === "BACKUP_CANCELLED") {
        // Cancelou a conferência: mantém a frase digitada para a pessoa tentar de novo sem redigitar.
        setCancelNotice(PHRASE_CHECK_CANCELLED_TEXT);
        return;
      }
      setActionError(errorText("restore", keyError, target.destination));
      // Erros de digitação da frase mantêm o campo (o cancelamento da conferência, acima, também);
      // os demais limpam o texto digitado.
      if (
        keyError.code !== "BACKUP_KEY_WRONG_PHRASE" &&
        keyError.code !== "BACKUP_KEY_PHRASE"
      ) {
        setPhraseInput("");
      }
    } finally {
      restoreMutation.reset();
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
      if (!local && !refusedBusy && aliveRef.current) settleRemoteRun();
    }
  }

  function refetchStatusIfKeyLost(code: string) {
    if (
      code === "BACKUP_KEY_NOT_CONFIGURED" ||
      code === "BACKUP_KEY_CORRUPT" ||
      code === "BACKUP_KEY_KEYRING_UNAVAILABLE"
    ) {
      void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
    }
  }

  async function handleBackup() {
    const target = currentTarget();
    if (target === null) return;
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    setSelectedRestore(null);
    setBackupReport(null);
    // No remoto, status e lista só são relidos por `rereadAfterRun`.
    const local = target.destination === "local";
    let refusedBusy = false;
    try {
      const report = await backupMutation.mutateAsync(target);
      if (!aliveRef.current) return;
      setBackupReport(report);
      if (local) void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      if (!aliveRef.current) return;
      const backupError = asAppError(error);
      refusedBusy = backupError.code === "BACKUP_ACCOUNT_BUSY";
      if (backupError.code === "BACKUP_CANCELLED") {
        setCancelNotice(BACKUP_CANCELLED_TEXT);
        return;
      }
      setActionError(errorText("backup", backupError, target.destination));
      if (local) refetchStatusIfKeyLost(backupError.code);
      invalidatePendingIfSwap(backupError);
      // Um arquivo mais novo que apareceu depois da lista responde assim no backup: relê a lista,
      // que é quem abre o aviso.
      if (local && backupError.code === "BACKUP_STORE_STATE_MISMATCH") {
        void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
      }
    } finally {
      backupMutation.reset();
      // Recusado por conta ocupada: a operação em curso é outra, e segue acompanhada. Com a tela
      // desmontada, quem relê é a montagem nova.
      if (!local && !refusedBusy && aliveRef.current) settleRemoteRun();
    }
  }

  async function handleIgnoreForeign(files: ForeignBackupFile[]) {
    const target = currentTarget();
    if (target === null) return;
    const targetKey = destinationKeyRef.current;
    setActionError(null);
    clearIgnoreNotice();
    try {
      const outcome = await ignoreMutation.mutateAsync({ ...target, files });
      if (aliveRef.current && destinationKeyRef.current === targetKey) {
        setForeignPending(null);
        setIgnoreOutcome(outcome);
      }
    } catch (error) {
      if (!aliveRef.current || destinationKeyRef.current !== targetKey) return;
      clearIgnoreNotice();
      const ignoreError = asAppError(error);
      setActionError(errorText("ignore_foreign", ignoreError, target.destination));
      refetchStatusIfKeyLost(ignoreError.code);
      invalidatePendingIfSwap(ignoreError);
    } finally {
      ignoreMutation.reset();
      // Relê também depois de erro: o ignorar pode ter sido gravado antes de a resposta falhar.
      void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    }
  }

  async function handleRestoreBackup() {
    const target = currentTarget();
    if (target === null || selectedRestore === null) return;
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    const local = target.destination === "local";
    let refusedBusy = false;
    try {
      const report = await restoreBackupMutation.mutateAsync({
        destination: target.destination,
        storeDir: target.storeDir,
        id: selectedRestore.id,
      });
      if (!aliveRef.current) return;
      setRestorePrepared(report);
      setSelectedRestore(null);
      setBackupReport(null);
      void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
      if (local) void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
    } catch (error) {
      if (!aliveRef.current) return;
      const restoreError = asAppError(error);
      refusedBusy = restoreError.code === "BACKUP_ACCOUNT_BUSY";
      if (restoreError.code === "BACKUP_CANCELLED") {
        setCancelNotice(RESTORE_CANCELLED_TEXT);
        return;
      }
      setActionError(errorText("restore_backup", restoreError, target.destination));
      if (local) refetchStatusIfKeyLost(restoreError.code);
      if (
        restoreError.code === "BACKUP_UNKNOWN_VERSION" ||
        // arquivo mais novo surgido depois da lista: a releitura é quem abre o aviso
        restoreError.code === "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION"
      ) {
        setSelectedRestore(null);
        if (local) void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] });
      }
      void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
    } finally {
      restoreBackupMutation.reset();
      if (!local && !refusedBusy && aliveRef.current) settleRemoteRun();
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
        setActionError(errorText("restart", asAppError(error), activeDestination));
        void queryClient.invalidateQueries({ queryKey: ["encrypted-restore-pending"] });
      })
      .finally(() => {
        restartMutation.reset();
      });
  }

  async function refreshStatus() {
    setActionError(null);
    clearIgnoreNotice();
    setCancelNotice(null);
    void pendingQuery.refetch();
    // Uma leitura por vez: no remoto, status e lista juntos disputam o portão da conta.
    if (hasTarget) await statusQuery.refetch();
    // Sem cancelar a releitura que o fim do status já começou: o comando cancelado segue no portão.
    void queryClient.invalidateQueries({ queryKey: ["encrypted-backups"] }, { cancelRefetch: false });
  }

  // Com uma operação em curso, "conta ocupada" é ela mesma: não é um erro a mostrar. Nem durante a
  // releitura que vem logo depois dela.
  const busyByOperation = (error: unknown) =>
    (remoteOperation !== null || statusQuery.isFetching || listQuery.isFetching) &&
    asAppError(error).code === "BACKUP_ACCOUNT_BUSY";
  const statusCancelled =
    activeDestination === "remote" &&
    statusQuery.isError &&
    asAppError(statusQuery.error).code === "BACKUP_CANCELLED";
  const probeCancelledNotice =
    cancelNotice === SERVICE_CHECK_CANCELLED_TEXT || statusCancelled;
  const shownCancelNotice =
    cancelNotice ?? (statusCancelled ? SERVICE_CHECK_CANCELLED_TEXT : null);
  const statusErrorHidden = (error: unknown) => {
    if (busyByOperation(error)) return true;
    if (activeDestination !== "remote") return false;
    const code = asAppError(error).code;
    if (code === "BACKUP_CANCELLED") return true;
    // "Conta ocupada" observada enquanto a sonda de outra montagem rodava: depois do cancelamento
    // fica o aviso dele; o botão "Check service again" relê o status.
    return code === "BACKUP_ACCOUNT_BUSY" && probeCancelledNotice;
  };
  const shownError =
    actionError ??
    (configQuery.isError ? errorText("config", asAppError(configQuery.error), activeDestination) : null) ??
    (pendingQuery.isError ? errorText("pending", asAppError(pendingQuery.error), activeDestination) : null) ??
    (statusQuery.isError && !statusErrorHidden(statusQuery.error)
      ? errorText("status", asAppError(statusQuery.error), activeDestination)
      : null) ??
    (ready && listQuery.isError && !busyByOperation(listQuery.error)
      ? errorText("list", asAppError(listQuery.error), activeDestination)
      : null);

  const backupDescription =
    activeDestination === "local"
      ? "Save an encrypted copy of your database and attachment folders to the backup folder above."
      : "Save an encrypted copy of your database and attachment folders to the Anchor backup service.";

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
        <Field label="Backup destination">
          <div className="flex flex-wrap gap-2">
            <Button
              type="button"
              variant={activeDestination === "local" ? "default" : "outline"}
              data-testid="backup-destination-local"
              disabled={remoteConnected || busyDestination || showRemoteSwitchWarning}
              onClick={() => void selectDestination("local")}
            >
              This computer
            </Button>
            <Button
              type="button"
              variant={activeDestination === "remote" ? "default" : "outline"}
              data-testid="backup-destination-remote"
              disabled={busyDestination || showRemoteSwitchWarning}
              onClick={() => void selectDestination("remote")}
            >
              Anchor backup service
            </Button>
          </div>
        </Field>
      )}

      {remoteConnected && !restorePending && begun === null && (
        <p className="text-sm text-muted-foreground" data-testid="backup-local-needs-disconnect">
          {LOCAL_NEEDS_DISCONNECT}
        </p>
      )}

      {showRemoteSwitchWarning && !restorePending && begun === null && (
        <div className="flex flex-col gap-3 rounded-md border p-3" data-testid="backup-switch-warning">
          <p className="text-sm">{REMOTE_SWITCH_WARNING}</p>
          <div className="flex gap-2">
            <Button
              type="button"
              data-testid="backup-switch-continue"
              disabled={busyDestination}
              onClick={continueToRemote}
            >
              Continue
            </Button>
            <Button
              type="button"
              variant="outline"
              data-testid="backup-switch-cancel"
              disabled={busyDestination}
              onClick={() => setShowRemoteSwitchWarning(false)}
            >
              Cancel
            </Button>
          </div>
        </div>
      )}

      {!restorePending && begun === null && !showRemoteSwitchWarning && activeDestination === "local" && (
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
              disabled={
                checkingDestination ||
                ignoreMutation.isPending ||
                restoreBackupMutation.isPending ||
                saveFolderMutation.isPending
              }
            />
            <Button
              type="button"
              variant="outline"
              data-testid="backup-key-choose-folder"
              disabled={
                ignoreMutation.isPending ||
                beginMutation.isPending ||
                restoreBackupMutation.isPending ||
                saveFolderMutation.isPending ||
                checkingDestination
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
                ignoreMutation.isPending ||
                restoreBackupMutation.isPending ||
                saveFolderMutation.isPending ||
                checkingDestination
              }
              onClick={() => void applyFolder(folderInput)}
            >
              Use this folder
            </Button>
          </div>
        </Field>
      )}

      {!restorePending && begun === null && !showRemoteSwitchWarning && activeDestination === "remote" && (
        <div className="flex flex-col gap-3" data-testid="backup-remote-section">
          {remoteConnected ? (
            <div className="flex flex-col gap-3 rounded-md border p-3" data-testid="backup-remote-account">
              <p className="text-sm" data-testid="backup-remote-account-id">
                {`Connected account: ${connectedAccount ?? ""}`}
              </p>
              {confirmingDisconnect ? (
                <div className="flex flex-col gap-3" data-testid="backup-remote-disconnect-confirm">
                  <p className="text-sm">{DISCONNECT_CONFIRM}</p>
                  <div className="flex gap-2">
                    <Button
                      type="button"
                      data-testid="backup-remote-disconnect-submit"
                      disabled={disconnectMutation.isPending || connectMutation.isPending}
                      onClick={() => void handleDisconnect()}
                    >
                      {disconnectMutation.isPending ? "Disconnecting..." : "Disconnect"}
                    </Button>
                    <Button
                      type="button"
                      variant="outline"
                      data-testid="backup-remote-disconnect-cancel"
                      disabled={disconnectMutation.isPending}
                      onClick={() => setConfirmingDisconnect(false)}
                    >
                      Cancel
                    </Button>
                  </div>
                </div>
              ) : (
                <Button
                  type="button"
                  variant="outline"
                  className="w-fit"
                  data-testid="backup-remote-disconnect"
                  disabled={busyDestination}
                  onClick={() => {
                    setActionError(null);
                    setConfirmingDisconnect(true);
                  }}
                >
                  Disconnect...
                </Button>
              )}
            </div>
          ) : (
            <div className="flex flex-col gap-3" data-testid="backup-remote-connect">
              <p className="text-sm text-muted-foreground">
                Connect your Anchor account to store encrypted backups in the Anchor backup service.
              </p>
              <div className="flex gap-2">
                <Button
                  type="button"
                  className="w-fit"
                  data-testid="backup-remote-connect-button"
                  disabled={connectMutation.isPending}
                  onClick={() => void handleConnect()}
                >
                  {connectMutation.isPending
                    ? "Waiting for the browser sign-in..."
                    : "Connect Anchor account"}
                </Button>
                {connectMutation.isPending && (
                  <Button
                    type="button"
                    variant="outline"
                    data-testid="backup-remote-cancel-login"
                    disabled={cancelLoginMutation.isPending}
                    onClick={() => void handleCancelLogin()}
                  >
                    Cancel
                  </Button>
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {disconnectNotice && (
        <p className="text-sm text-amber-600" data-testid="backup-disconnect-notice">
          {disconnectNotice}
        </p>
      )}

      {ignoreOutcome && (
        <p className="text-sm text-muted-foreground" data-testid="backup-foreign-notice">
          {ignoreNoticeText(ignoreOutcome, listBlocked ? (foreignPending ?? ignoreOutcome.blocking) : 0)}
        </p>
      )}

      {shownError && (
        <p className="text-red-600" data-testid="backup-key-error">
          {shownError}
        </p>
      )}

      {remoteOperation !== null && (
        <div className="flex flex-col gap-2">
          <p className="text-sm text-muted-foreground" data-testid="backup-remote-progress">
            {progressText(remoteOperation)}
          </p>
          <Button
            type="button"
            variant="outline"
            className="w-fit"
            data-testid="backup-remote-cancel"
            disabled={cancelRunMutation.isPending || remoteOperation.cancelling}
            onClick={() => void handleCancelRemote(remoteOperation)}
          >
            {cancelRunMutation.isPending || remoteOperation.cancelling
              ? "Cancelling..."
              : remoteOperation.kind === "backup"
                ? "Cancel backup"
                : remoteOperation.kind === "restore"
                  ? "Cancel restore"
                  : "Cancel check"}
          </Button>
        </div>
      )}
      {shownCancelNotice && (
        <p className="text-sm text-amber-600" data-testid="backup-remote-notice">
          {shownCancelNotice}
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
      ) : showRemoteSwitchWarning ? null : !hasTarget ? (
        activeDestination === "local" ? (
          <p className="text-sm text-muted-foreground">
            Choose the folder where your encrypted backups will be stored.
          </p>
        ) : null
      ) : statusQuery.isPending ? (
        remoteOperation?.kind === "service_check" ? null : (
          <p className="text-sm text-muted-foreground">
            {activeDestination === "local" ? "Checking the folder..." : "Checking the Anchor backup service..."}
          </p>
        )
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
                  <p className="mt-1 text-sm text-muted-foreground">{backupDescription}</p>
                </div>
                <Button
                  type="button"
                  className="w-fit"
                  data-testid="backup-now"
                  disabled={
                    remoteOperation !== null ||
                    backupMutation.isPending ||
                    restoreBackupMutation.isPending ||
                    !pendingResolved ||
                    selectedRestore !== null ||
                    listBlocked ||
                    ignoreMutation.isPending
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
                {listBlocked && (
                  <ForeignBackupsPanel
                    key={destinationKey}
                    destination={activeDestination}
                    storeDir={activeDestination === "local" ? chosenFolder : null}
                    destinationKey={destinationKey}
                    busy={
                      backupMutation.isPending ||
                      restoreBackupMutation.isPending ||
                      ignoreMutation.isPending
                    }
                    listFailedAt={listQuery.errorUpdatedAt}
                    waiting={!listQuery.isError || listQuery.isFetching || statusQuery.isFetching}
                    onIgnore={handleIgnoreForeign}
                    onPendingCount={setForeignPending}
                    describeError={(error) => errorText("list_foreign", error, activeDestination)}
                  />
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
                        disabled={
                          remoteOperation !== null ||
                          restoreBackupMutation.isPending ||
                          !pendingResolved ||
                          listBlocked ||
                          ignoreMutation.isPending
                        }
                        onClick={() => void handleRestoreBackup()}
                      >
                        {restoreBackupMutation.isPending ? "Preparing restore..." : "Restore and continue"}
                      </Button>
                      {/* No serviço, quem interrompe é o "Cancel restore"; dois "Cancel" confundiriam. */}
                      {!(activeDestination === "remote" && restoreBackupMutation.isPending) && (
                        <Button
                          type="button"
                          variant="outline"
                          data-testid="backup-restore-cancel"
                          disabled={restoreBackupMutation.isPending}
                          onClick={() => setSelectedRestore(null)}
                        >
                          Cancel
                        </Button>
                      )}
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
                            {activeDestination === "local"
                              ? `${listQuery.data.unreadable} backup${listQuery.data.unreadable === 1 ? "" : "s"} could not be read with the key on this computer.`
                              : `${listQuery.data.unreadable} backup${listQuery.data.unreadable === 1 ? "" : "s"} on the Anchor backup service could not be read with the key on this computer.`}
                          </p>
                        )}
                        {listQuery.data.versions.length === 0 ? (
                          <p className="text-sm text-muted-foreground" data-testid="backup-empty">
                            {activeDestination === "local"
                              ? "No backups in this folder yet."
                              : "No backups on the Anchor backup service yet."}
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
            activeDestination === "local" ? (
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
            ) : (
              <>
                <p className="text-sm text-muted-foreground">
                  Your Anchor backup service has no backup key yet. Create one now and Anchor will
                  show your 24-word recovery phrase once.
                </p>
                <Button
                  type="button"
                  className="w-fit"
                  data-testid="backup-key-create"
                  disabled={beginMutation.isPending}
                  onClick={() => void handleBegin()}
                >
                  {beginMutation.isPending ? "Creating..." : "Create backup key"}
                </Button>
              </>
            )
          )}
          {statusQuery.data === "must_type_phrase" && (
            <>
              <p className="text-sm text-muted-foreground">
                {activeDestination === "local"
                  ? "This computer does not have the backup key yet. Choose the folder with your backups and enter your 24-word recovery phrase."
                  : "This computer does not have the backup key yet. Enter your 24-word recovery phrase to open the backups in your Anchor account."}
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
                disabled={
                  restoreMutation.isPending ||
                  remoteOperation !== null ||
                  phraseInput.trim() === ""
                }
                onClick={() => void handleRestore()}
              >
                {restoreMutation.isPending ? "Checking..." : "Use recovery phrase"}
              </Button>
            </>
          )}
        </div>
      ) : null)}

      {begun === null && !showRemoteSwitchWarning && (hasTarget || pendingQuery.isError) && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="w-fit"
          data-testid="backup-key-refresh"
          disabled={
            statusQuery.isFetching ||
            pendingQuery.isFetching ||
            ignoreMutation.isPending ||
            remoteReading ||
            remoteOperation !== null ||
            (activeDestination === "remote" && startingHere)
          }
          onClick={() => void refreshStatus()}
        >
          {activeDestination === "local" ? "Check folder again" : "Check service again"}
        </Button>
      )}
    </div>
  );
}

export default BackupKeySection;
