import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";
const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearCopyStatus: { args: ["bool"], returns: "bool" },
});
type Copy = { op: "copy"; fail: boolean };
const app = host<typeof symbols, Copy, boolean>({
  open: () => symbols,
  act: (s, a) => s.tearCopyStatus(a.fail),
});
export default test<Copy, undefined, { app: typeof app }>({
  id: "config-copy-status", maxSteps: 3, hosts: { app },
  choices: () => [true, false].map(fail => choice<Copy>({op: "copy", fail})),
  act(w, a) { w.hosts.app.send(a); },
  reply(w, { action }, ok) { expect(ok, "accurate-copy-status").toEqual(!action.fail); },
});
