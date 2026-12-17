import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppError } from "../types";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import Field from "../components/Field";

// ADR 0012, P44 (f), PR B — a tela da chave do backup cifrado. Os 5 comandos já recusam tudo pelo
// backend e pelo módulo `backup`; aqui só se decide o texto pelo `code` (nunca pela `message`) e se
// evita guardar a frase no cache do React Query (`gcTime: 0` e `reset()` depois de cada chamada) ou
// deixar o `Pending` no Rust quando a tela desmonta (limpeza com `ref`).
type KeyStatus = "ready" | "may_generate" | "must_type_phrase";
type BegunKey = { phrase: string; positions: number[] };
type KeyCommand = "status" | "begin" | "confirm" | "cancel" | "restore";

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
    default:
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
  const pendingRef = useRef(false);
  const aliveRef = useRef(true);

  // Ao desmontar com uma frase pendente, descarta o `Pending` no Rust. `catch` silencioso: com o
  // módulo desligado o `cancel` é recusado (limite registrado no PENDING/P44 f) e a tela já sumiu.
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (pendingRef.current) void invoke("cancel_backup_key").catch(() => {});
    };
  }, []);

  const statusQuery = useQuery<KeyStatus, AppError>({
    queryKey: ["backup-key-status", chosenFolder],
    queryFn: () => invoke("backup_key_status", { storeDir: chosenFolder as string }),
    enabled: chosenFolder !== null,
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
    setChosenFolder(folder);
    void queryClient.invalidateQueries({ queryKey: ["backup-key-status"] });
  }

  function applyFolder() {
    const folder = folderInput.trim();
    if (folder === "") return;
    chooseFolder(folder);
  }

  async function chooseFromDialog() {
    try {
      const picked = await open({ directory: true, multiple: false });
      if (typeof picked === "string") {
        setFolderInput(picked);
        chooseFolder(picked);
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

  function refreshStatus() {
    setActionError(null);
    void statusQuery.refetch();
  }

  const shownError =
    actionError ??
    (statusQuery.isError ? errorText("status", asAppError(statusQuery.error)) : null);

  return (
    <div className="flex flex-col gap-4" data-testid="backup-key-section">
      <div>
        <h3 className="text-sm font-semibold text-muted-foreground">Encrypted backup</h3>
        <p className="mt-1 text-sm text-muted-foreground">
          The key and recovery phrase that protect your encrypted backups. Keep your recovery phrase
          offline: it is the only copy.
        </p>
      </div>

      {begun === null && (
        <Field label="Backup folder">
          <div className="flex flex-col gap-2 sm:flex-row">
            <Input
              data-testid="backup-key-folder"
              value={folderInput}
              onChange={(event) => setFolderInput(event.target.value)}
              placeholder="/path/to/backup-folder"
              autoComplete="off"
              spellCheck={false}
              autoCorrect="off"
            />
            <Button
              type="button"
              variant="outline"
              data-testid="backup-key-choose-folder"
              disabled={beginMutation.isPending}
              onClick={() => void chooseFromDialog()}
            >
              Choose folder...
            </Button>
            <Button
              type="button"
              variant="outline"
              data-testid="backup-key-use-folder"
              disabled={folderInput.trim() === ""}
              onClick={applyFolder}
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

      {begun !== null ? (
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
            <p className="text-sm" data-testid="backup-key-ready">
              Your backup key is stored on this computer.
            </p>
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
      ) : null}

      {begun === null && chosenFolder !== null && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="w-fit"
          data-testid="backup-key-refresh"
          disabled={statusQuery.isFetching}
          onClick={refreshStatus}
        >
          Check folder again
        </Button>
      )}
    </div>
  );
}

export default BackupKeySection;
