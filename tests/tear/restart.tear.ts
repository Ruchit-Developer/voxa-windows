import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";
const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearRestartIdle: { args: ["i32"], returns: "bool" },
});
type Work = { op: "check"; work: number };
const app = host<typeof symbols, Work, boolean>({
  open: () => symbols,
  act: (s, a) => s.tearRestartIdle(a.work),
});
export default test<Work, undefined, { app: typeof app }>({
  id: "restart-only-idle", maxSteps: 4, hosts: { app },
  choices: () => [1, 0, 2, 3].map(work => choice<Work>({op: "check", work})),
  act(w, a) { w.hosts.app.send(a); },
  reply(w, { action }, idle) { expect(idle, "no-restart-during-preview").toEqual(action.work === 0); },
});
