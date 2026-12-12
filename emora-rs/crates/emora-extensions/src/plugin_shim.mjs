// Shim sidecar plugin EMORA (Rust Fase 6): memuat entry JS legacy plugin
// dan mengekspos tool-nya lewat JSON-lines stdin/stdout.
// Protokol: {"method":"list_tools"} -> {"tools":[{name,description,schema}]}
//           {"method":"call_tool","name":..,"input":{..}} -> {"result":..}|{"error":..}
// stderr diteruskan apa adanya (bukan protokol).
import readline from "node:readline";
import path from "node:path";
import { pathToFileURL } from "node:url";

const entry = process.argv[2];
let tools = [];
let loadError = null;

function zodToJsonSchema(schema) {
  // Best-effort tanpa dependency baru: coba zod-to-json-schema bila
  // tersedia di node_modules plugin/root, else baca schema.shape.
  try {
    if (!schema || typeof schema !== "object") return null;
    if (schema.type === "object" && schema.properties) return schema; // sudah JSON schema
    const shape = typeof schema.shape === "object" ? schema.shape : null;
    if (shape) {
      const properties = {};
      const required = [];
      for (const [key, field] of Object.entries(shape)) {
        const desc = field?.description || field?._def?.description || "";
        const typeName = field?._def?.typeName || "";
        let type = "string";
        if (/Number/.test(typeName)) type = "number";
        else if (/Boolean/.test(typeName)) type = "boolean";
        else if (/Array/.test(typeName)) type = "array";
        else if (/Object/.test(typeName)) type = "object";
        properties[key] = desc ? { type, description: desc } : { type };
        if (!/Optional|Default/.test(typeName)) required.push(key);
      }
      return { type: "object", properties, ...(required.length ? { required } : {}) };
    }
  } catch {}
  return { type: "object", properties: {} };
}

async function load() {
  try {
    let mod;
    try {
      mod = await import(pathToFileURL(path.resolve(entry)).href);
    } catch (e) {
      // Entry CommonJS: coba require lewat createRequire.
      const { createRequire } = await import("node:module");
      const require = createRequire(import.meta.url);
      mod = require(path.resolve(entry));
    }
    const exported = mod.default || mod.tools || mod;
    tools = Array.isArray(exported) ? exported : [exported].filter(Boolean);
    tools = tools.filter((t) => t && typeof t.name === "string");
    if (!tools.length) loadError = "Entry plugin tidak meng-export array tool.";
  } catch (e) {
    loadError = `Gagal memuat entry plugin: ${e.message}`;
  }
}

await load();

const rl = readline.createInterface({ input: process.stdin });
for await (const line of rl) {
  if (!line.trim()) continue;
  let req;
  try {
    req = JSON.parse(line);
  } catch {
    continue;
  }
  try {
    if (req.method === "list_tools") {
      if (loadError) {
        console.log(JSON.stringify({ error: loadError }));
      } else {
        console.log(
          JSON.stringify({
            tools: tools.map((t) => ({
              name: t.name,
              description: t.description || "",
              schema: zodToJsonSchema(t.schema) || { type: "object", properties: {} },
            })),
          })
        );
      }
    } else if (req.method === "call_tool") {
      if (loadError) {
        console.log(JSON.stringify({ error: loadError }));
        continue;
      }
      const tool = tools.find((t) => t.name === req.name);
      if (!tool) {
        console.log(JSON.stringify({ error: `Tool tidak ditemukan: ${req.name}` }));
        continue;
      }
      const input = req.input || {};
      let result;
      if (typeof tool.invoke === "function") result = await tool.invoke(input);
      else if (typeof tool.func === "function") result = await tool.func(input);
      else if (typeof tool.execute === "function") result = await tool.execute(input);
      else if (typeof tool.call === "function") result = await tool.call(input);
      else throw new Error(`Tool ${req.name} tidak punya invoke/func/execute.`);
      console.log(
        JSON.stringify({ result: typeof result === "string" ? result : JSON.stringify(result) })
      );
    } else {
      console.log(JSON.stringify({ error: `Method tidak dikenal: ${req.method}` }));
    }
  } catch (e) {
    console.log(JSON.stringify({ error: e.message || String(e) }));
  }
}
