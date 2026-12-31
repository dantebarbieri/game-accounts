<script lang="ts">
  import type { AccountsClient } from "@danteb/accounts-client";
  import { accountStore } from "./store.js";
  let { client, open = $bindable(false) }: { client: AccountsClient; open?: boolean } = $props();
  const account = $derived(accountStore(client));
  let dialog: HTMLDialogElement;
  let failed = $state(false);
  $effect(() => { if (dialog) { if (open && !dialog.open) dialog.showModal(); else if (!open && dialog.open) dialog.close(); } });
  /** The page can change its address while this is mounted, and the links return to it. */
  function current(op?: "login" | "signup" | "upgrade") {
    const update = (event: Event) => { (event.currentTarget as HTMLAnchorElement).href = client.loginUrl(op); };
    return { onpointerenter: update, onpointerdown: update, onfocus: update, oncontextmenu: update, onclick: update };
  }
  async function guest() {
    failed = false;
    try { await client.continueAsGuest(); open = false; } catch { failed = true; }
  }
</script>
<dialog bind:this={dialog} onclose={() => open = false}>
  <h2>One account for all your games</h2>
  <p><a href={client.loginUrl()} {...current()} target="_blank" rel="noopener noreferrer">Sign in to your saved account</a></p>
  {#if $account.account?.kind === "guest"}
    <p>You're playing as the guest {$account.account.name}. Signing in leaves this guest behind. To keep it, save it instead.</p>
    <p><a href={client.loginUrl("upgrade")} {...current("upgrade")} target="_blank" rel="noopener noreferrer">Save this guest account</a></p>
  {:else if !$account.account}
    <button onclick={guest}>Continue as guest</button>
    <p>New here? <a href={client.loginUrl("signup")} {...current("signup")} target="_blank" rel="noopener noreferrer">Create a new account</a></p>
  {/if}
  {#if failed}<p role="alert">Could not continue as a guest. Please try again.</p>{/if}
  <button onclick={() => open = false}>Close</button>
</dialog>
<style>dialog{max-width:28rem;border:1px solid #718096;border-radius:.8rem;padding:1.5rem;font:inherit}dialog::backdrop{background:#0008}button{font:inherit;margin:.3rem;cursor:pointer}</style>
