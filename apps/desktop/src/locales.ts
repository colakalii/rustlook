// Translation tables built from the Turkish source strings (see i18n.ts).
import { PART1 } from "./locales/part1";
import { PART2 } from "./locales/part2";
import { PART3 } from "./locales/part3";

const ALL: Record<string, [string, string, string]> = { ...PART1, ...PART2, ...PART3 };

function column(i: 0 | 1 | 2): Record<string, string> {
  return Object.fromEntries(Object.entries(ALL).map(([tr, t]) => [tr, t[i]]));
}

export const EN = column(0);
export const DE = column(1);
export const ES = column(2);
