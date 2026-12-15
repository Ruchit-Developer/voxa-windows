import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearDistinctMenu: { args: ["i32"], returns: "bool" },
});
type Action = { op: "check"; bank: number };
const menu = host<typeof symbols, Action, boolean>({
  open: () => symbols,
  act: (app, a) => app.tearDistinctMenu(a.bank),
});
export default test<Action, undefined, { menu: typeof menu }>({
  id: "unique-menu-chords", maxSteps: 4, hosts: { menu },
  choices: w => [choice<Action>({ op: "check", bank: w.step - 1 })],
  act(w, a) { w.hosts.menu.send(a); },
  reply(w, _, result) { expect(result, "unique-labels-and-chords").toEqual(true); },
});
