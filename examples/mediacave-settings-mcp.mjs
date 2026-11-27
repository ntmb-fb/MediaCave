import { createInterface } from 'node:readline';

const url = process.env.MEDIACAVE_SETTINGS_URL;
const token = process.env.MEDIACAVE_SETTINGS_TOKEN;
if (!url || !token) {
  console.error('Set MEDIACAVE_SETTINGS_URL and MEDIACAVE_SETTINGS_TOKEN.');
  process.exit(1);
}
const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
for await (const line of lines) {
  if (!line.trim()) continue;
  let request;
  try {
    request = JSON.parse(line);
    const response = await fetch(url, {
      method: 'POST',
      headers: {
        Authorization: 'Bearer ' + token,
        'Content-Type': 'application/json',
        Accept: 'application/json, text/event-stream'
      },
      redirect: 'error',
      signal: AbortSignal.timeout(30000),
      body: line
    });
    if (!response.ok) throw new Error('MediaCave returned HTTP ' + response.status);
    if (response.status !== 202) console.log(JSON.stringify(await response.json()));
  } catch (error) {
    if (!request || Object.hasOwn(request, 'id')) {
      console.log(JSON.stringify({ jsonrpc: '2.0', id: request?.id ?? null,
        error: { code: -32000, message: error.message } }));
    }
  }
}
