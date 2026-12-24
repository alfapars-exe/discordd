// Prints the page's URL, errors and an expression's value over CDP.
const [port, expression] = process.argv.slice(2);
(async () => {
  const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
  console.log(list.map((t) => `${t.type} ${t.url}`));
  const page = list.find((t) => t.type === "page"); const ws = new WebSocket(page.webSocketDebuggerUrl); let id = 0;
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.method) console.log(d.method, JSON.stringify(d.params).slice(0, 600)); if (d.id === 4) { console.log("value", JSON.stringify(d.result).slice(0, 1500)); process.exit(0); } };
  ws.onopen = () => { for (const [method, params] of [["Runtime.enable"], ["Log.enable"], ["Page.enable"], ["Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }]]) ws.send(JSON.stringify({ id: ++id, method, params })); };
})();
