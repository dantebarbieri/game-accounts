<script lang="ts">
  import type { AccountsClient } from "@danteb/accounts-client";
  let { client, open = $bindable(false) }: { client: AccountsClient; open?: boolean } = $props();
  let dialog: HTMLDialogElement;
  let popupBlocked = $state(false);
  $effect(() => { if (dialog) { if (open && !dialog.open) dialog.showModal(); else if (!open && dialog.open) dialog.close(); } });
  function popup() { popupBlocked = !client.openPopup(); }
</script>
<dialog bind:this={dialog} onclose={() => open = false}>
  <h2>One identity for all your games</h2>
  <p>Keep playing as a guest, or save your account with a passkey, Discord, GitHub or Google.</p>
  <p><a href={client.loginUrl("upgrade")} target="_blank" rel="noopener noreferrer">Save this guest account</a></p>
  <p><a href={client.loginUrl()} target="_blank" rel="noopener noreferrer">Sign in to an existing account</a></p>
  <p>If browser privacy settings block the embedded session, connect directly:</p>
  <button onclick={popup}>Open first-party accounts window</button>
  {#if popupBlocked}<p role="alert">Allow popups for this game, then try again.</p>{/if}
  <button onclick={() => open = false}>Keep playing</button>
</dialog>
<style>dialog{max-width:28rem;border:1px solid #718096;border-radius:.8rem;padding:1.5rem;font:inherit}dialog::backdrop{background:#0008}button{font:inherit;margin:.3rem;cursor:pointer}</style>
