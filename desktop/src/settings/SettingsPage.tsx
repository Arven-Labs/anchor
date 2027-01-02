import { useState } from "react";
import TruthIdSettingsSection from "../truthid/TruthIdSettingsSection";
import DataSourcesSection from "./DataSourcesSection";
import StorageSettingsSection from "./StorageSettingsSection";
import BackupSettingsSection, { type RestoreNotice } from "./BackupSettingsSection";
import BackupKeySection from "./BackupKeySection";
import { useModules } from "../modules/useModules";
import WorkspaceFileSection from "./WorkspaceFileSection";
import TaxSettingsSection from "./TaxSettingsSection";
import CurrencySettingsSection from "./CurrencySettingsSection";
import IngestionSettingsSection from "./IngestionSettingsSection";
import ModulesSettingsSection from "./ModulesSettingsSection";
import WalletViewerSettingsSection from "./WalletViewerSettingsSection";
import AboutSection from "./AboutSection";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";

// Fase 20 (Sessão 101): a seção "IA" (chaves de API Gemini/Claude/OpenAI) saiu
// junto com toda a IA do Anchor — o Warden virou a única interface de IA do
// ecossistema.
// "TruthID" migrou pra cá na Sessão 54 (era aba própria no nav principal,
// "TruthID Sync") — pedido explícito do dono do projeto. Confirma que o
// layout de sidebar + conteúdo já pensado pra caber mais de uma seção
// (comentário original, quando só "IA" existia) funcionou sem redesenho;
// ainda sem abstração de registro de seções — só 2 itens, não vale a pena.
const SECTIONS = ["TruthID", "Data sources", "Storage", "Backup", "Taxes", "Currency", "Modules", "Wallet viewer", "Updates", "About"] as const;

type SettingsPageProps = {
  onBack: () => void;
  workspaceId: number;
  lastRestore: RestoreNotice | null;
  onDatabaseReplaced: (notice: RestoreNotice) => void;
};

function SettingsPage({ onBack, workspaceId, lastRestore, onDatabaseReplaced }: SettingsPageProps) {
  const [section, setSection] = useState<(typeof SECTIONS)[number]>("TruthID");
  const { isEnabled } = useModules();

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center gap-3">
          <Button variant="outline" size="sm" data-testid="settings-back" onClick={onBack}>
            ← Back
          </Button>
          <CardTitle>Settings</CardTitle>
        </div>
      </CardHeader>
      <CardContent className="flex gap-6">
        <nav className="flex w-40 shrink-0 flex-col gap-1">
          {SECTIONS.map((s) => (
            <button
              key={s}
              type="button"
              data-testid={`settings-section-${s}`}
              onClick={() => setSection(s)}
              className={`rounded-md px-3 py-2 text-left text-sm ${
                section === s
                  ? "bg-muted font-medium"
                  : "text-muted-foreground hover:bg-muted/50"
              }`}
            >
              {s}
            </button>
          ))}
        </nav>
        <div className="flex-1">
          {section === "TruthID" && <TruthIdSettingsSection />}
          {section === "Data sources" && <DataSourcesSection />}
          {section === "Storage" && <StorageSettingsSection />}
          {section === "Backup" && (
            <div className="flex flex-col gap-8">
              {isEnabled("backup") && <BackupKeySection />}
              <WorkspaceFileSection workspaceId={workspaceId} />
              <BackupSettingsSection lastRestore={lastRestore} onDatabaseReplaced={onDatabaseReplaced} />
            </div>
          )}
          {section === "Taxes" && <TaxSettingsSection />}
          {section === "Currency" && <CurrencySettingsSection workspaceId={workspaceId} />}
          {section === "Modules" && <ModulesSettingsSection />}
          {section === "Wallet viewer" && <WalletViewerSettingsSection />}
          {section === "Updates" && <IngestionSettingsSection />}
          {section === "About" && <AboutSection />}
        </div>
      </CardContent>
    </Card>
  );
}

export default SettingsPage;
