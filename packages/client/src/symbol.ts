export function formatAccountSymbol(symbol?: string | null): string {
  if (!symbol) return "👤";
  if (!/^[a-z]{2}$/i.test(symbol)) return symbol;
  return String.fromCodePoint(
    ...Array.from(symbol.toUpperCase(), letter => 0x1f1e6 + letter.charCodeAt(0) - 65)
  );
}
