# @danteb/accounts-svelte

Svelte 5 source components and a readable store for accounts-client v0.1.0.
Your Svelte bundler compiles these components; no application CSS is required.

```svelte
<script lang="ts">
  import { onMount } from "svelte";
  import { AccountsClient } from "@danteb/accounts-client";
  import { AccountChip, ResumeBanner, SignInDialog } from "@danteb/accounts-svelte";
  const client = new AccountsClient();
  let open = $state(false);
  onMount(() => { void client.start(); return () => client.destroy(); });
</script>
<AccountChip {client} onSignIn={() => open = true} />
<SignInDialog {client} bind:open />
<ResumeBanner {client} />
```

`ResumeBanner` accepts an optional `game` filter. `accountStore(client)` adapts
the shared client's subscription without starting it or owning its lifetime.
Sign-in and upgrade run on accounts pages; the dialog offers a user-initiated
first-party popup when embedded sessions are unavailable (cookies turned off, or a blocked frame).
No tokens are exposed by components or stored persistently.
