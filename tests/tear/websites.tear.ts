import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearWebsite: { args: ["cstring", "bool"], returns: "cstring" },
});
type Action = { op: "parse"; address: string };
const sites = host<typeof symbols, Action, string[]>({
  open: () => symbols,
  act(app, { address }) {
    return [app.tearWebsite(Buffer.from(address + "\0"), true).toString(),
            app.tearWebsite(Buffer.from("https://" + address + "\0"), false).toString()];
  },
});

export default test<Action, undefined, { sites: typeof sites }>({
  id: "website-settings", maxSteps: 8, hosts: { sites },
  choices: () => ["Docs.Example.com", "docs.example.com:443/path", "docs.example.com/?next=/help", "docs.example.com/?next=https://other.example/"]
    .map(address => choice<Action>({ op: "parse", address })),
  act(w, a) { w.hosts.sites.send(a); },
  reply(w, sent, hosts) {
    expect(hosts, "same-host-as-browser").toEqual(["docs.example.com", "docs.example.com"]);
  },
});
