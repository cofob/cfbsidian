// Makes crypto.json with the code of note-publish: bun tests/note-publish/make.ts <folder of note-publish>
import { join, resolve } from "node:path";

const lib = resolve(process.argv[2], "web/src/lib");
const { deriveKeys, encrypt, toBase64Url } = await import(join(lib, "crypto.ts"));
const { opaqueId } = await import(join(lib, "publish.ts"));

const secret = toBase64Url(Uint8Array.from({ length: 32 }, (_, i) => i * 7));
const keys = await deriveKeys(secret);
const files = [];
for (const [path, content] of [
  ["Note.md", "# Title\n"],
  ["Папка/Заметка.md", "Привет, мир"],
  ["empty.txt", ""],
]) {
  const blob = toBase64Url(await encrypt(keys, new TextEncoder().encode(content)));
  files.push({ path, content, id: await opaqueId(secret, path), blob });
}
await Bun.write(join(import.meta.dir, "crypto.json"), `${JSON.stringify({ secret, files }, null, 2)}\n`);
