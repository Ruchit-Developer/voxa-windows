// Executed by a fresh permission-restricted Node process. Only the source and
// current text cross stdin. Never forward exceptions or console output to Voxa.
'use strict';
const { stripTypeScriptTypes } = require('node:module');
const vm = require('node:vm');
const fs = require('node:fs');
if (Number(process.versions.node.split('.')[0]) < 26 ||
    !process.permission || process.permission.has('net') ||
    process.permission.has('child') || process.permission.has('fs.read') ||
    process.permission.has('fs.write')) process.exit(2);
try {
    const [source, text] = JSON.parse(fs.readFileSync(0, 'utf8'));
    const code = stripTypeScriptTypes(source, { mode: 'strip' });
    const context = vm.createContext(Object.assign(Object.create(null), { input: text }), {
        codeGeneration: { strings: false, wasm: false },
        microtaskMode: 'afterEvaluate'
    });
    const result = vm.runInContext('"use strict";\n' + code + '\n;transform(input)', context, { timeout: 150 });
    if (typeof result !== 'string' || !result.trim() || !result.isWellFormed() ||
        result.includes('\0') || Buffer.byteLength(result) > 65536) process.exit(3);
    process.stdout.write(result);
} catch (error) {
    process.exit(error?.code === 'ERR_SCRIPT_EXECUTION_TIMEOUT' ? 4 : 3);
}
