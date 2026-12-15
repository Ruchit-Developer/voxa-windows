import { assert, choice, expect, host, test } from "@anomaly/tear/mbt";
import { connect } from "./mcp";

type Request = { op: "ping" } | { op: "summarize"; amount: string };

const mcp = host<Awaited<ReturnType<typeof connect>>, Request, string>({
  open: () => connect(),
  async act({ request }, a) {
    if (a.op === "ping") return (await request("ping")).id;
    const reply = await request("tools/call", {
      name: "summarize", arguments: { text: `We approved ${a.amount}.` },
    });
    return JSON.parse(reply.result.content[0].text).summary;
  },
  close({ child }) { child.stdin.end(); },
});

export default test<Request, undefined, { mcp: typeof mcp }>({
  id: "meeting-amounts", hosts: { mcp }, maxSteps: 8,
  choices: () => [choice<Request>({ op: "ping" }),
    ...["$25", "$250", "$2.50"].map(amount => choice<Request>({ op: "summarize", amount }))],
  act(w, a) { w.hosts.mcp.send(a); },
  reply(w, { action }, output) {
    if (action.op === "ping") expect(output, "ping-id").toEqual("ping");
    else assert(typeof output === "string" && output.includes(action.amount),
      "decision-amount", `Missing ${action.amount} in ${JSON.stringify(output)}`);
  },
});
