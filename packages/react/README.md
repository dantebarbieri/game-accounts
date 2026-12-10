# @danteb/accounts-react

React 18+ hooks for `@danteb/accounts-client`.

```tsx
const client = new AccountsClient();
root.render(<AccountsProvider client={client}><App /></AccountsProvider>);
function App() {
  const { account, status, games } = useAccount();
  return <p>{account?.name ?? status} · {games.length} active games</p>;
}
```

Also exports `useAccountsClient`, `useActiveGames`, `useYourTurnCount` and
`useAccountEvents`. Memoize event callbacks when appropriate. The provider starts
the supplied client but does not destroy a potentially shared client: its owner
must call `client.destroy()` after unmounting. Server rendering uses an idle
snapshot; authentication begins in an effect. Handle unavailable accounts without
blocking offline game modes. See the client README for popup/security constraints.
