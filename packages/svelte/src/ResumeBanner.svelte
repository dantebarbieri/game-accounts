<script lang="ts">
  import type { AccountsClient } from "@danteb/accounts-client";
  import { accountStore } from "./store.js";
  let { client, game }: { client: AccountsClient; game?: string } = $props();
  const account = $derived(accountStore(client));
  const active = $derived($account.games.filter(item => !game || item.game === game));
  function safeLink(value: string) {
    try { const url = new URL(value); return url.protocol === "https:" && !url.username && !url.password ? url.href : undefined; } catch { return undefined; }
  }
</script>
{#if active.length}
  <aside aria-label="Resume your games">
    <h2>Your games</h2>
    <ul>{#each active as item (item.match)}
      <li><a href={safeLink(item.url)}>Resume {item.game}</a>
        {#if item.your_turn}<strong>Your turn</strong>{/if}
        {#if item.deadline}<span>Due <time datetime={item.deadline}>{new Date(item.deadline).toLocaleString()}</time></span>{/if}
      </li>
    {/each}</ul>
  </aside>
{/if}
<style>aside{padding:1rem;border:1px solid #718096;border-radius:.6rem}h2{font-size:1rem;margin:0}li{margin:.5rem 0}strong,li span{margin-left:.5rem}a{color:inherit}</style>
