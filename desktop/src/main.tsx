import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import App from "./App";
import "./index.css";

// O transporte do `invoke` do Tauri é IPC local, não usa a rede: com o padrão `online`, o evento `offline` da janela
// pausaria toda mutation e todo novo fetch de query (a estrela ficaria presa em `isPending` e nada gravaria). Com
// "always" nada pausa: um comando que o backend faz na rede passa a falhar com o erro dele (as queries tentam 3 vezes
// por padrão antes de mostrar, e algumas usam `retry: false`), em vez de ficar parado. E `refetchOnReconnect` vira `false` por padrão com "always", então volta
// explícito: ao reconectar, as queries ativas e velhas são relidas, como antes.
const queryClient = new QueryClient({
  defaultOptions: {
    queries: { networkMode: "always", refetchOnReconnect: true },
    mutations: { networkMode: "always" },
  },
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <QueryClientProvider client={queryClient}>
      <App />
    </QueryClientProvider>
  </React.StrictMode>,
);
