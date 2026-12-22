'use strict';
// Sets version.json to today's date plus a two-digit revision: 2026122201, then 2026122202 if you bump again the same day.
const fs = require('fs');
const path = require('path');

const file = path.join(__dirname, 'version.json');
const d = new Date();
const today = String(d.getFullYear()) + String(d.getMonth() + 1).padStart(2, '0') + String(d.getDate()).padStart(2, '0');
let cur = '';
try { cur = String(JSON.parse(fs.readFileSync(file, 'utf8')).version || ''); } catch (e) { /* first run */ }
const n = cur.startsWith(today) ? Number(cur.slice(8)) + 1 : 1;
if (n > 99) { console.error('More than 99 revisions today. Try again tomorrow.'); process.exit(1); }
const next = today + String(n).padStart(2, '0');
fs.writeFileSync(file, JSON.stringify({ version: next }, null, 2) + '\n');
console.log('version ' + (cur || '(none)') + ' -> ' + next);
console.log('Next: git add version.json && git commit -m "Version ' + next + '" && git push');
