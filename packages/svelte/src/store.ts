import type { Readable } from "svelte/store";
import type { AccountsClient, AccountState } from "@danteb/accounts-client";
export function accountStore(client: AccountsClient): Readable<AccountState> {
  return { subscribe(run) { run(client.getState()); return client.subscribe(() => run(client.getState())); } };
}
