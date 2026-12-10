<script lang="ts">
  import { formatAccountSymbol, type AccountsClient } from "@danteb/accounts-client";
  import { accountStore } from "./store.js";
  let { client, onSignIn }: { client: AccountsClient; onSignIn?: () => void } = $props();
  const account = $derived(accountStore(client));
  const turns = $derived($account.games.filter(game => game.your_turn).length);
</script>
<div class="account-chip" aria-live="polite">
  {#if $account.account}
    <a href={client.settingsUrl()} target="_blank" rel="noopener noreferrer">
      <span aria-hidden="true">{formatAccountSymbol($account.account.flag)}</span>
      {$account.account.name}
      {#if $account.account.kind === "bot"}<span>BOT</span>{/if}
      {#if turns}<span aria-label={`${turns} games waiting for your turn`}>Your turn ({turns})</span>{/if}
    </a>
    {#if $account.account.kind === "guest"}<button onclick={() => onSignIn ? onSignIn() : window.open(client.loginUrl("upgrade"), "_blank", "noopener,noreferrer")}>Save account</button>{/if}
  {:else}
    <button onclick={() => onSignIn ? onSignIn() : window.open(client.loginUrl(), "_blank", "noopener,noreferrer")} disabled={$account.status === "connecting"}>{$account.status === "connecting" ? "Connecting…" : "Sign in"}</button>
  {/if}
  {#if $account.status === "unavailable"}<span role="status">Accounts unavailable. Local play still works.</span>{/if}
</div>
<style>
  .account-chip{display:flex;align-items:center;gap:.6rem;flex-wrap:wrap;font:inherit}.account-chip a{color:inherit;text-decoration:none;display:flex;gap:.4rem;align-items:center}button{font:inherit;cursor:pointer}span[role=status]{font-size:.85em}
</style>
