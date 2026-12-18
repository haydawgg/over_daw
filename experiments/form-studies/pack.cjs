// Optional: consolidate the offline entry point for a single-file handoff.
// Usage: node pack.cjs /path/to/OverDAW-Form-Studies.html
"use strict";
const fs = require("node:fs"),
  path = require("node:path");
const target = process.argv[2];
if (!target) {
  console.error("Usage: node pack.cjs output.html");
  process.exit(2);
}
// Produce the same portable document from LF and Windows CRLF checkouts.
const src = (name) =>
  fs.readFileSync(path.join(__dirname, name), "utf8").replace(/\r\n/g, "\n");
const standalone = src("index.html")
  .replace(
    '<link rel="stylesheet" href="lab.css">',
    () => "<style>" + src("lab.css") + "</style>",
  )
  .replace(
    /<script src="([\w-]+\.js)"><\/script>/g,
    (_, file) => "<script>" + src(file) + "</script>",
  );
fs.writeFileSync(target, standalone, { flag: "wx" });
console.log(path.resolve(target));
