import { choice, expect, host, test } from "@anomaly/tear/mbt";
import { connect } from "./mcp";

type Action = { op: "summarize"; text: string; expected: string };
const native = host<Awaited<ReturnType<typeof connect>>, Action, string>({
  open: () => connect(),
  async act({ request }, { text }) {
    const response = await request("tools/call", { name: "summarize", arguments: { text } });
    return JSON.parse(response.result.content[0].text).summary;
  },
  close({ child }) { child.stdin.end(); },
});

export function minutes(id: string, samples: [string, string][]) {
  return test<Action, undefined, { native: typeof native }>({
    id, hosts: { native }, maxSteps: 5,
    choices: () => samples.map(([text, expected]) => choice<Action>({ op: "summarize", text, expected })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, result) { expect(result, id).toEqual(action.expected); },
  });
}
