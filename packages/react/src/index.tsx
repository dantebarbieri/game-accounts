import { createContext, createElement, useContext, useEffect, useSyncExternalStore, type ReactNode } from "react";
import { AccountsClient, type AccountState, type ServerEvent } from "@danteb/accounts-client";
const Context = createContext<AccountsClient | null>(null);
const serverState: AccountState = { status: "idle", account: null, games: [], matchmaking: null };
export interface AccountsProviderProps { client: AccountsClient; children: ReactNode; autoStart?: boolean }
/** The owner of a shared client is responsible for calling destroy when it is no longer needed. */
export function AccountsProvider({ client, children, autoStart = true }: AccountsProviderProps) {
  useEffect(() => { if (autoStart) void client.start(); }, [client, autoStart]);
  return createElement(Context.Provider, { value: client }, children);
}
export function useAccountsClient(): AccountsClient {
  const client = useContext(Context);
  if (!client) throw new Error("Wrap your app in AccountsProvider");
  return client;
}
export function useAccount(): AccountState & { client: AccountsClient } {
  const client = useAccountsClient();
  const state = useSyncExternalStore(client.subscribe, client.getState, () => serverState);
  return { ...state, client };
}
export function useActiveGames() { return useAccount().games; }
export function useYourTurnCount(): number { return useActiveGames().filter(game => game.your_turn).length; }
export function useAccountEvents(listener: (event: ServerEvent) => void): void {
  const client = useAccountsClient();
  useEffect(() => client.onEvent(listener), [client, listener]);
}
