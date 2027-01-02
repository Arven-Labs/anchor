import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import HomeSection from "./home/HomeSection";
import StockLookupPanel, { type ResearchView } from "./stock-lookup/StockLookupPanel";
import AlertsPanel from "./alerts/AlertsPanel";
import PortfolioPanel from "./portfolio/PortfolioPanel";
import FinancesPanel from "./finances/FinancesPanel";
import WorkspaceGate from "./workspace/WorkspaceGate";
import SettingsPage from "./settings/SettingsPage";
import { RestoreMessage, type RestoreNotice } from "./settings/BackupSettingsSection";
import {
  checkForUpdate,
  UPDATE_CHECK_KEY,
  type UpdateCheckError,
  type UpdateStatus,
} from "./settings/updateCheck";
import GlobalSearch from "./nav/GlobalSearch";
import PendingPanel from "./pending/PendingPanel";
import { PendingNavContext, type PendingFocus } from "./pending/PendingNav";
import type { AssetClass } from "./portfolio/types";
import WalletViewerPanel from "./wallet-viewer/WalletViewerPanel";
import { WALLET_VIEWER_SETTINGS_KEY, type WalletViewerSettings } from "./wallet-viewer/types";
import { useModules } from "./modules/useModules";
import OnboardingGate, { NEEDS_ONBOARDING_KEY } from "./modules/OnboardingGate";
import { Button } from "@/components/ui/button";
import {
  HomeIcon,
  InboxIcon,
  SearchIcon,
  WalletIcon,
  LandmarkIcon,
  BellIcon,
  EyeIcon,
  SettingsIcon,
  LogOutIcon,
} from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";

// Fase 10, item 8, Sessão 51 — a antiga aba solta "Crypto Score" foi
// absorvida por Research (agora um seletor de classe ali, junto com Ação/
// FII/ETF) — pedido explícito do dono do projeto pra unificar as duas
// telas. `run_crypto_collector`/`crypto_indicators` no backend não mudaram
// de nome, só o lugar de onde a UI os chama (StockLookupPanel.tsx →
// CryptoLookupSection.tsx). Sessão 54: mesma lógica pra "TruthID Sync" —
// virou uma seção dentro de Configurações (`SettingsPage.tsx` →
// `TruthIdSettingsSection.tsx`), não mais aba própria aqui. Sessão 56: a
// aba "Valuation" (seletor de modelo + 8 forms) migrou pra dentro de
// Research/análise de ação (`StockAnalysisSection.tsx` → botão "New
// Valuation" → `models/NewValuationDialog.tsx`) — os modelos servem pra
// "empresas", não só uma tela solta, e a lista "Saved Valuations" foi
// junto (mesmo componente `valuations/SavedValuationsPanel.tsx`, agora
// aberto via popup em vez de toggle de aba).
const SECTIONS = {
  home: { label: "Home", icon: HomeIcon },
  lookup: { label: "Research", icon: SearchIcon },
  portfolio: { label: "Portfolio", icon: WalletIcon },
  finances: { label: "General Finances", icon: LandmarkIcon },
  pending: { label: "Pending", icon: InboxIcon },
  alerts: { label: "Alerts", icon: BellIcon },
  // ADR 0002 — visualizador de wallets, módulo opcional: a aba só aparece com o módulo ligado
  // (Settings → Wallet viewer). Fica fora da carteira de investimentos de propósito.
  wallets: { label: "Wallets", icon: EyeIcon },
} as const;

type SectionKey = keyof typeof SECTIONS;

// Sem lib de rotas — app desktop de janela única não tem barra de endereço
// pra uma URL de verdade ganhar alguma coisa. Esse estado troca a tela
// inteira (Tabs vs Configurações). A tela de chat saiu na Fase 20.
type AppView = "main" | "settings";

function App() {
  const [workspaceId, setWorkspaceId] = useState<number | null>(null);
  const [view, setView] = useState<AppView>("main");
  const [section, setSection] = useState<SectionKey>("home");
  const [assetClass, setAssetClass] = useState<AssetClass>("acao_br");
  const [activeTicker, setActiveTicker] = useState<string | null>(null);
  const [researchView, setResearchView] = useState<ResearchView>("asset");
  // Revisão que a aba Pending abre na chegada (vem de um import); some ao trocar de aba à mão.
  const [pendingFocus, setPendingFocus] = useState<PendingFocus | null>(null);
  // P58 — resumo (ou erro) do último restore. Aparece na escolha de Workspace até a pessoa entrar em um,
  // e em Settings → Backup até o próximo restore.
  const [restoreNotice, setRestoreNotice] = useState<RestoreNotice | null>(null);
  const [noticeOnGate, setNoticeOnGate] = useState(false);

  const queryClient = useQueryClient();
  // Fase 35, entrega 6 — selo da aba Pending: soma das filas de revisão do Workspace.
  const pendingCountsQuery = useQuery<{ total: number }, Error>({
    queryKey: ["pending-counts", workspaceId],
    queryFn: () => invoke("count_pending", { workspaceId }),
    enabled: workspaceId !== null,
  });
  const pendingTotal = pendingCountsQuery.data?.total ?? 0;

  // ADR 0002 — só mostra a aba "Wallets" com o módulo ligado. Desligado (ou ainda carregando),
  // quem estava nela volta para Home.
  const walletViewerQuery = useQuery<WalletViewerSettings, Error>({
    queryKey: WALLET_VIEWER_SETTINGS_KEY,
    queryFn: () => invoke("wallet_viewer_get_settings"),
  });
  const walletViewerEnabled = walletViewerQuery.data?.enabled === true;
  // ADR 0009 — módulos por instalação: a aba de um módulo desligado some. Ligado por padrão enquanto a
  // leitura carrega (ver `useModules`); o wallet viewer segue por `wallet_viewer_get_settings`.
  const { isEnabled } = useModules();
  // ADR 0009 — instalação nova (nenhuma linha em `app_modules`): a escolha dos módulos vem antes de existir
  // Workspace. É preferência, não segurança: se a leitura falhar o app segue com o padrão do catálogo.
  const onboardingQuery = useQuery<boolean, Error>({
    queryKey: NEEDS_ONBOARDING_KEY,
    queryFn: () => invoke("needs_module_onboarding"),
    // Sem retry: falhar deixa o app seguir com o padrão em vez de segurar a tela em "Loading..." por ~7 s.
    // `staleTime: Infinity`: sem refazer ao refocar a janela, senão um "Skip" (ou uma falha só na 1ª leitura)
    // trocaria a tela no meio do uso quando a releitura voltasse `true`. Só a escolha em si (`invalidate`) ou um restore de backup a refaz.
    staleTime: Infinity,
    retry: false,
  });
  const financesEnabled = isEnabled("financas");
  const alertsEnabled = isEnabled("alertas");
  const sectionVisible: Record<SectionKey, boolean> = {
    home: true,
    lookup: true,
    portfolio: true,
    finances: financesEnabled,
    pending: true,
    alerts: alertsEnabled,
    wallets: walletViewerEnabled,
  };
  const visibleSections = Object.entries(SECTIONS).filter(([key]) => sectionVisible[key as SectionKey]);
  const shownSection: SectionKey = sectionVisible[section] ? section : "home";
  // A aba atual pode ter ficado escondida (módulo desligado em Settings): o estado vai para a Home de fato,
  // senão religar o módulo faria a tela saltar de volta para ela sem ninguém pedir.
  const currentSectionVisible = sectionVisible[section];
  useEffect(() => {
    if (!currentSectionVisible) setSection("home");
  }, [currentSectionVisible]);

  // Fase 6.5 — checagem silenciosa de versão nova ao abrir o app; falha de rede é ignorada
  // (sem retry). Compartilha a query com Settings → About, onde há o botão manual.
  const updateQuery = useQuery<UpdateStatus, UpdateCheckError>({
    queryKey: UPDATE_CHECK_KEY,
    queryFn: checkForUpdate,
    staleTime: Infinity,
    retry: false,
  });
  const updateAvailable = updateQuery.data?.update_available === true;

  function selectSection(next: SectionKey) {
    setPendingFocus(null);
    // Importações e coletores mexem nas filas por fora desta tela; trocar de aba reconta.
    queryClient.invalidateQueries({ queryKey: ["pending-counts"] });
    setSection(next);
  }

  function openPending(focus?: PendingFocus) {
    setPendingFocus(focus ?? null);
    setSection("pending");
  }

  function handleGlobalSearch(nextAssetClass: AssetClass, ticker: string) {
    setAssetClass(nextAssetClass);
    setActiveTicker(ticker);
    setResearchView("asset");
    setSection("lookup");
  }

  // P20 — volta à tela vazia de Research (a dos atalhos de juros, câmbio e Screener).
  function backToResearchHome() {
    setActiveTicker(null);
    setResearchView("asset");
  }

  function openRates() {
    setResearchView("rates");
    setSection("lookup");
  }

  function openFx() {
    setResearchView("fx");
    setSection("lookup");
  }

  function openScreener() {
    setResearchView("screener");
    setSection("lookup");
  }

  // P58 — o restore trocou o banco: nada do que a tela guardava por id continua valendo.
  function handleDatabaseReplaced(notice: RestoreNotice) {
    setRestoreNotice(notice);
    setNoticeOnGate(true);
    setPendingFocus(null);
    setView("main");
    setWorkspaceId(null);
  }

  function enterWorkspace(id: number) {
    setNoticeOnGate(false);
    setRestoreNotice(null);
    setWorkspaceId(id);
  }

  if (workspaceId === null) {
    // Sem a resposta ainda não se sabe qual tela mostrar: esperar evita piscar a escolha de Workspace.
    if (onboardingQuery.isPending) {
      return (
        <main className="mx-auto max-w-6xl p-8">
          <p className="text-muted-foreground">Loading...</p>
        </main>
      );
    }
    return (
      <main className="mx-auto max-w-6xl p-8">
        {noticeOnGate && restoreNotice && <RestoreMessage notice={restoreNotice} className="mx-auto max-w-md" />}
        {onboardingQuery.data === true ? <OnboardingGate /> : <WorkspaceGate onEnter={enterWorkspace} />}
      </main>
    );
  }

  if (view === "settings") {
    return (
      <main className="mx-auto max-w-6xl p-8">
        <SettingsPage
          onBack={() => setView("main")}
          workspaceId={workspaceId}
          lastRestore={restoreNotice}
          onDatabaseReplaced={handleDatabaseReplaced}
        />
      </main>
    );
  }

  return (
    <PendingNavContext.Provider value={openPending}>
      <header className="sticky top-0 z-10 border-b border-border/80 bg-background/85 backdrop-blur supports-backdrop-filter:bg-background/60">
        {/* grid-cols 1fr/2fr/1fr — os dois lados dividem o espaço em
            frações IGUAIS entre si (por isso a busca fica de verdade no
            centro da janela, não só no meio do espaço sobrando), e o meio
            ganha o dobro pra crescer/encolher junto com o redimensionamento
            em vez de ficar travado num tamanho fixo. minmax(max-content,1fr)
            nos lados é só uma trava de segurança pra nunca cortar a navbar/
            ícones caso o conteúdo deles precise de mais que a fração exata.
            Nomes das abas ficam escondidos (só ícone + tooltip) até a
            janela passar de 1900px — com nomes visíveis a navbar fica bem
            mais larga que os ícones e puxa a centralização; abaixo desse
            tamanho fica só ícone pros dois lados baterem certo. Pedido
            explícito depois de ida e volta: centralizar sempre > nomes
            sempre visíveis. */}
        <div className="grid grid-cols-[minmax(max-content,1fr)_minmax(0,2fr)_minmax(max-content,1fr)] items-center gap-3 px-3 py-3">
          <Tabs
            value={shownSection}
            onValueChange={(value) => selectSection(value as SectionKey)}
            className="min-w-0 justify-self-start"
          >
            <TooltipProvider>
              <TabsList className="h-9 gap-0.5 rounded-xl bg-muted/60 p-1 ring-1 ring-border/60">
                {visibleSections.map(([key, { label, icon: Icon }]) => (
                  <Tooltip key={key}>
                    <TooltipTrigger asChild>
                      <TabsTrigger
                        value={key}
                        data-testid={`nav-${key}`}
                        className={
                          "gap-1.5 rounded-lg px-2.5 min-[1900px]:px-3" +
                          (shownSection === key
                            ? " bg-primary/15 text-primary dark:bg-primary/15 dark:text-primary"
                            : "")
                        }
                      >
                        <Icon />
                        <span className="hidden min-[1900px]:inline">{label}</span>
                        {key === "pending" && pendingTotal > 0 && (
                          <span
                            data-testid="pending-badge"
                            className="min-w-4 rounded-full bg-primary px-1 text-center text-[10px] leading-4 font-semibold text-primary-foreground"
                          >
                            {pendingTotal}
                          </span>
                        )}
                      </TabsTrigger>
                    </TooltipTrigger>
                    <TooltipContent side="bottom" className="min-[1900px]:hidden">
                      {label}
                    </TooltipContent>
                  </Tooltip>
                ))}
              </TabsList>
            </TooltipProvider>
          </Tabs>

          <div className="w-full max-w-3xl justify-self-center">
            <GlobalSearch assetClass={assetClass} onSearch={handleGlobalSearch} />
          </div>

          <div className="flex items-center gap-1 justify-self-end">
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              className="relative"
              data-testid="open-settings"
              onClick={() => setView("settings")}
            >
              <SettingsIcon />
              {updateAvailable && (
                <span
                  data-testid="update-badge"
                  title={`Version ${updateQuery.data?.latest} is available (Settings → About)`}
                  className="absolute right-0.5 top-0.5 size-2 rounded-full bg-primary"
                />
              )}
              <span className="sr-only">
                {updateAvailable ? "Settings (update available)" : "Settings"}
              </span>
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              onClick={() => setWorkspaceId(null)}
            >
              <LogOutIcon />
              <span className="sr-only">Switch Workspace</span>
            </Button>
          </div>
        </div>
      </header>

      <main className="px-4 py-6">
        <Tabs
          value={shownSection}
          onValueChange={(value) => selectSection(value as SectionKey)}
        >
          <TabsContent value="home">
            <HomeSection workspaceId={workspaceId} onOpenRates={openRates} />
          </TabsContent>

          <TabsContent value="lookup">
            <StockLookupPanel
              workspaceId={workspaceId}
              assetClass={assetClass}
              activeTicker={activeTicker}
              view={researchView}
              onOpenRates={openRates}
              onOpenFx={openFx}
              onOpenScreener={openScreener}
              onBack={backToResearchHome}
            />
          </TabsContent>

          <TabsContent value="portfolio">
            <PortfolioPanel workspaceId={workspaceId} />
          </TabsContent>

          <TabsContent value="finances">
            <FinancesPanel workspaceId={workspaceId} />
          </TabsContent>

          <TabsContent value="pending">
            <PendingPanel workspaceId={workspaceId} initialFocus={pendingFocus} />
          </TabsContent>

          <TabsContent value="alerts">
            <AlertsPanel />
          </TabsContent>

          {walletViewerEnabled && (
            <TabsContent value="wallets">
              <WalletViewerPanel />
            </TabsContent>
          )}
        </Tabs>
      </main>
    </PendingNavContext.Provider>
  );
}

export default App;
