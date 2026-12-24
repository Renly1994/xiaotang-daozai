import { build } from "vite";
import react from "@vitejs/plugin-react";
import { writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL(".", import.meta.url));
const result = await build({root, plugins:[react()], build:{write:false}});
const get = (name) => result.output.find(item => item.fileName.endsWith(name));
const js = get(".js"), css = get(".css");
const html = get("index.html").source.replace(/<script[^>]*src="[^"]+"[^>]*><\/script>/,
  () => '<script type="module">'+js.code.replace(/<\/script/gi,"<\\/script")+'</script>')
  .replace(/<link[^>]+rel="stylesheet"[^>]*>/, () => "<style>"+css.source+"</style>");
await writeFile(new URL("embedded.html",import.meta.url),html);
