import { dlopen } from "bun:ffi";
import { host } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  wouldLearn: { args: ["cstring", "cstring"], returns: "bool" },
});
export type Correction = { op: "correct"; text: string };
export const learning = host<typeof symbols, Correction, boolean>({
  open: () => symbols,
  act(app, { text }) {
    return app.wouldLearn(Buffer.from(text + "\0"), Buffer.from(text.replace("Sarah", "Sara") + "\0"));
  },
});
