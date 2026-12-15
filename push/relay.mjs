// One private service per owner and APNs environment, behind a trusted TLS terminator.
import { createHash, createPrivateKey, sign } from 'node:crypto'
import { lstatSync, readFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { connect } from 'node:http2'
import { DatabaseSync } from 'node:sqlite'
import { pathToFileURL } from 'node:url'

const key = s => typeof s === 'string' && /^[0-9a-f]{64}$/.test(s)
const exact = (o, fields) => o && Object.keys(o).sort().join(' ') === fields
const topic = 'dev.wangjx.SimpleMail.ios'
const hosts = { development: 'https://api.sandbox.push.apple.com', production: 'https://api.push.apple.com' }
const encode = value => Buffer.from(JSON.stringify(value)).toString('base64url')

export function provider({ team, keyId, environment }, pem, dial = connect) {
  const privateKey = createPrivateKey(pem)
  if (privateKey.asymmetricKeyDetails?.namedCurve !== 'prime256v1' ||
      ![team, keyId].every(id => /^[A-Z0-9]{10}$/.test(id)) || !Object.hasOwn(hosts, environment)) throw Error()
  let session, issued, jwt
  return (token, payload) => new Promise((resolve, reject) => {
    const now = Math.floor(Date.now() / 1000)
    if (!jwt || now - issued >= 3000 || now < issued) {
      const input = encode({ alg: 'ES256', kid: keyId }) + '.' + encode({ iss: team, iat: now })
      jwt = input + '.' + sign('sha256', Buffer.from(input), { key: privateKey, dsaEncoding: 'ieee-p1363' }).toString('base64url')
      issued = now
    }
    if (!session || session.closed || session.destroyed) {
      const client = dial(hosts[environment], { minVersion: 'TLSv1.2' })
      client.on('error', () => client.destroy())
      client.on('goaway', () => client.close())
      session = client
    }
    const req = session.request({
      ':method': 'POST', ':path': '/3/device/' + token, authorization: 'bearer ' + jwt,
      'apns-topic': topic, 'apns-push-type': 'alert', 'apns-priority': '10',
      'apns-expiration': '0', 'apns-collapse-id': payload.message, 'content-type': 'application/json'
    })
    const timer = setTimeout(() => { reject(); req.destroy() }, 10000)
    let status, body = ''
    req.on('response', h => { status = h[':status'] })
    req.on('data', data => { if (body.length < 4096) body += data })
    req.on('error', reject)
    req.on('close', () => { clearTimeout(timer); reject() })
    req.on('end', () => {
      clearTimeout(timer)
      if (status === 200) return resolve('accepted')
      let reason
      try { reason = JSON.parse(body).reason } catch { return reject() }
      if ((status === 410 && ['Unregistered', 'ExpiredToken'].includes(reason)) ||
          (status === 400 && ['BadDeviceToken', 'DeviceTokenNotForTopic'].includes(reason))) return resolve('invalid')
      if ([400, 403, 404, 405, 413, 429].includes(status) && reason) return resolve('rejected')
      reject()
    })
    req.end(JSON.stringify(payload))
  })
}

export function relay(db, config, push) {
  const { environment, clients } = config
  if (!Object.hasOwn(hosts, environment) || !Object.entries(clients).every(([id, c]) =>
    key(id) && ['sender', 'device'].includes(c.role) && Array.isArray(c.accounts) && c.accounts.every(key))) throw Error()
  db.exec(`PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, revision INTEGER, account TEXT, token TEXT UNIQUE, until INTEGER);
    CREATE TABLE IF NOT EXISTS events (account TEXT, message TEXT, PRIMARY KEY(account,message));
    CREATE TABLE IF NOT EXISTS service (id INTEGER PRIMARY KEY, environment TEXT);`)
  db.prepare('INSERT OR IGNORE INTO service VALUES (1,?)').run(environment)
  if (db.prepare('SELECT environment FROM service WHERE id=1').get().environment !== environment) throw Error()
  const authorized = d => clients[d.id]?.role === 'device' && clients[d.id].accounts.includes(d.account)
  for (const row of db.prepare('SELECT id,account FROM devices WHERE account IS NOT NULL').all()) {
    if (!authorized(row)) db.prepare('UPDATE devices SET account=NULL, token=NULL WHERE id=?').run(row.id)
  }
  return async (path, auth, data) => {
    if (!auth?.startsWith('Bearer ') || !key(auth.slice(7))) return 401
    const id = createHash('sha256').update(auth.slice(7)).digest('hex')
    const client = clients[id]
    if (!client || !data || typeof data !== 'object') return 403
    if (path === '/device' && client.role === 'device') {
      const { account, token, revision } = data
      const remove = account === null && token === null
      if (!exact(data, 'account environment revision token') || data.environment !== environment ||
          !Number.isSafeInteger(revision) || revision <= 0 ||
          (!remove && (!client.accounts.includes(account) || typeof token !== 'string' ||
            !/^(?:[a-f0-9]{2}){1,1024}$/.test(token)))) return 400
      // Keep a tombstone so late binds cannot undo a newer logout or token rotation.
      db.prepare('UPDATE devices SET account=NULL, token=NULL WHERE until<=? AND account IS NOT NULL').run(Date.now())
      const result = db.prepare(`INSERT INTO devices VALUES (?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,account=excluded.account,
        token=excluded.token,until=excluded.until WHERE excluded.revision > devices.revision`)
        .run(id, revision, account, token, Date.now() + 7 * 86400000)
      return result.changes ? 204 : 409
    }
    if (path !== '/event' || client.role !== 'sender') return 403
    const { account, message, badge } = data
    if (!exact(data, 'account badge message') || !client.accounts.includes(account) ||
        !key(message) || !Number.isSafeInteger(badge) || badge < 0 || badge > 2147483647) return 400
    // Autocommit before any I/O. A duplicate is never permission to retry a push.
    if (!db.prepare('INSERT OR IGNORE INTO events VALUES (?,?)').run(account, message).changes) return 409
    const payload = { aps: { alert: '收到新邮件', sound: 'default', badge }, account, message, environment }
    const bindings = db.prepare('SELECT * FROM devices WHERE account=?')
    const devices = bindings.all(account).filter(d => d.until > Date.now() && authorized(d))
    const results = await Promise.all(devices.map(async d => {
      if (!d.token) return 'invalid'
      const result = await push(d.token, payload).catch(() => 'unknown')
      if (result === 'invalid') db.prepare('UPDATE devices SET token=NULL WHERE id=? AND revision=?').run(d.id, d.revision)
      return result
    }))
    if (results.includes('accepted')) return 202
    return results.length ? 502 : 404
  }
}

export function server(handle) {
  const http = createServer(async (req, res) => {
    try {
      if (req.method !== 'POST' || req.headers['content-type'] !== 'application/json') return res.writeHead(400).end()
      const chunks = []
      let length = 0
      for await (const chunk of req) {
        if ((length += chunk.length) > 4096) return res.writeHead(413).end()
        chunks.push(chunk)
      }
      res.writeHead(await handle(req.url, req.headers.authorization, JSON.parse(Buffer.concat(chunks)))).end()
    } catch { res.writeHead(400).end() }
  })
  http.requestTimeout = 15000
  return http
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    process.umask(0o077)
    process.chdir(process.argv[2])
    for (const path of ['.', 'relay.json', 'provider.p8']) {
      const stat = lstatSync(path)
      if (stat.uid !== process.getuid() || stat.mode & 0o077 || (path !== '.' && !stat.isFile())) throw Error()
    }
    const config = JSON.parse(readFileSync('relay.json'))
    const handle = relay(new DatabaseSync('relay.sqlite'), config, provider(config, readFileSync('provider.p8')))
    server(handle).on('error', () => { console.error('Relay unavailable'); process.exitCode = 1 }).listen(8787, '127.0.0.1')
  } catch { console.error('Check private relay configuration'); process.exitCode = 1 }
}
