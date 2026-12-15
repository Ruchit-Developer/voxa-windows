import { assert, choice, host, test } from "@anomaly/tear/mbt";
import { connect } from "./mcp";

type Action = { op: "meeting"; option: "speakers" | "model" | "language"; value: string | number };
const fixtures = `${import.meta.dir}/../../target/tear-inputs`;
const server = host<Awaited<ReturnType<typeof connect>>, Action, string>({
  // Missing weights make it observable if Voxa proceeds to model loading.
  open: () => connect(["--audio-dir", fixtures], { ...process.env, HOME: fixtures }),
  async act({ request }, a) {
    const response = await request("tools/call", {
      name: a.op, arguments: { file: "empty.wav", [a.option]: a.value },
    });
    return response.error?.message ?? response.result.content[0].text;
  },
  close({ child }) { child.stdin.end(); },
});

export default test<Action, undefined, { server: typeof server }>({
  id: "audio-options", hosts: { server }, maxSteps: 6,
  choices: () => [
    choice<Action>({ op: "meeting", option: "speakers", value: "false" }),
    choice<Action>({ op: "meeting", option: "language", value: 42 }),
    choice<Action>({ op: "meeting", option: "model", value: 42 }),
  ],
  act(w, a) { w.hosts.server.send(a); },
  reply(w, { action }, message) {
    const diagnostic = String(message).toLowerCase();
    assert(!diagnostic.includes("model unavailable") &&
      (/invalid params|invalid arguments/.test(diagnostic) || diagnostic.includes(action.option)),
      "reject-wrong-type", `Invalid ${action.option} reached: ${message}`);
  },
});
