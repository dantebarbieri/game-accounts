# @danteb/accounts-svelte

Svelte 5 source components and a readable store for accounts-client v0.3.1.
Your Svelte bundler compiles these components; no application CSS is required.

```svelte
<script lang="ts">
  import { onMount } from "svelte";
  import { AccountsClient } from "@danteb/accounts-client";
  import { AccountChip, ResumeBanner, SignInDialog } from "@danteb/accounts-svelte";
  const client = new AccountsClient({ game: "skyjo" });
  let open = $state(false);
  onMount(() => { void client.start(); return () => client.destroy(); });
</script>
<AccountChip {client} onSignIn={() => open = true} />
<SignInDialog {client} bind:open />
<ResumeBanner {client} />
```

`ResumeBanner` accepts an optional `game` filter. `accountStore(client)` adapts
the shared client's subscription without starting it or owning its lifetime.
Sign-in and upgrade run on accounts pages. The chip and dialog offer signed-out
visitors "Sign in" first and "Continue as guest" second.
No tokens are exposed by components or stored persistently.
