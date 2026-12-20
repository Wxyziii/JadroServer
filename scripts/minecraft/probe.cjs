// Connect to a disposable, loopback-only server with an actual offline client.
const [edition, port, packages] = process.argv.slice(2);
const load = name => require(require.resolve(name, { paths: [packages] }));
const options = { host: '127.0.0.1', port: Number(port), username: 'JadroStage' };
const timer = setTimeout(() => {
  console.error(`${edition} client did not reach play state`);
  process.exit(1);
}, 25000);

function fail(error) {
  console.error(String(error));
  process.exit(1);
}

function success(client) {
  console.log(`${edition} client entered the world over ${options.host}:${port}`);
  clearTimeout(timer);
  client.close ? client.close() : client.end('staging complete');
  setTimeout(() => process.exit(0), 250);
}

if (edition === 'java') {
  const client = load('minecraft-protocol').createClient({ ...options, auth: 'offline' });
  client.once('error', fail);
  client.once('end', fail);
  client.once('login', () => { client.removeListener('end', fail); success(client); });
} else if (edition === 'bedrock') {
  const client = load('bedrock-protocol').createClient({
    ...options, offline: true, transport: 'raknet', followPort: false,
    raknetBackend: 'raknet-native', skipPing: true, version: '1.21.130',
    connectTimeout: 18000,
  });
  client.once('error', fail);
  client.once('spawn', () => success(client));
} else {
  fail('Unknown edition');
}
