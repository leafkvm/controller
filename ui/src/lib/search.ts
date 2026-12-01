// Case-, accent- and underscore-insensitive form for matching, so "sao
// paulo" finds America/Sao_Paulo and "cote" finds Côte d'Ivoire.
export function fold(text: string) {
  return text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase().replaceAll("_", " ");
}

// How well `needle` (already folded) matches `text` (already folded):
// 0 = prefix, 1 = prefix of a word inside, 2 = anywhere, undefined = no
// match. Callers combine it with their own per-field ranks.
export function matchRank(text: string, needle: string) {
  if (text.startsWith(needle)) return 0;
  if (text.includes(" " + needle) || text.includes("/" + needle)) return 1;
  if (text.includes(needle)) return 2;
  return undefined;
}
