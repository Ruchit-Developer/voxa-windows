import { createInterface } from "node:readline";
import { spawn } from "node:child_process";

export async function connect(args: string[] = [], env = process.env) {
  const child = spawn(`${import.meta.dir}/../../target/debug/voxa`, ["mcp", ...args], { env });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  async function request(method: string, params = {}) {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: method, method, params }) + "\n");
    const line = await lines.next();
    if (line.done) throw new Error("Voxa closed stdout");
    return JSON.parse(line.value);
  }
  await request("initialize", { protocolVersion: "2025-06-18", capabilities: {},
    clientInfo: { name: "tear", version: "1" } });
  child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
  return { child, request };
}
