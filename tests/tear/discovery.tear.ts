import { choice, expect, host, test } from "@anomaly/tear/mbt";
import { connect } from "./mcp";

type Action = { op: "schema"; tool: string };
const server = host<Awaited<ReturnType<typeof connect>>, Action, string[]>({
  open: () => connect(["--audio-dir", `${import.meta.dir}/../../target/tear-inputs`]),
  async act({ request }, { tool }) {
    const reply = await request("tools/list");
    const entry = reply.result.tools.find((t: { name: string }) => t.name === tool);
    return Object.keys(entry.inputSchema.properties).sort();
  },
  close({ child }) { child.stdin.end(); },
});

export default test<Action, undefined, { server: typeof server }>({
  id: "audio-discovery", maxSteps: 6, hosts: { server },
  choices: () => ["meeting", "summarize", "transcribe"].map(tool => choice<Action>({ op: "schema", tool })),
  act(w, a) { w.hosts.server.send(a); },
  reply(w, { action }, fields) {
    // Only meetings can label speakers. File imports return text and timing.
    const file = ["file", "language", "model"];
    expect(fields, "supported-fields").toEqual(action.tool === "meeting" ? [...file, "speakers"]
      : action.tool === "transcribe" ? file : ["text"]);
  },
});
