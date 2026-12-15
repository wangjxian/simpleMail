import assert from 'node:assert/strict'
import { createHash, generateKeyPairSync, randomBytes, verify } from 'node:crypto'
import { EventEmitter, once } from 'node:events'
import { readFileSync, writeFileSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import { provider, relay, server } from './relay.mjs'

const tmp = process.argv[2]
const event = JSON.parse(readFileSync(tmp + '/event.json'))
const { account, message } = event
const random = () => randomBytes(32).toString('hex')
const sender = random(), phone = random(), other = random()
const hash = s => createHash('sha256').update(s).digest('hex')
const environment = 'development'
const config = { environment, team: 'TESTTEAM01', keyId: 'TESTONLY01', clients: {
  [hash(sender)]: { role: 'sender', accounts: [account] },
  [hash(phone)]: { role: 'device', accounts: [account, other] }
} }
const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'prime256v1' })
const pem = privateKey.export({ format: 'pem', type: 'pkcs8' })
let token = random(), status = 200, reason, count = 0, payload, sessionJWT
const send = provider(config, pem, host => {
  assert.equal(host, 'https://api.sandbox.push.apple.com')
  const session = new EventEmitter()
  session.request = headers => {
    assert.equal(headers[':path'], '/3/device/' + token)
    assert.equal(headers['apns-topic'], 'dev.wangjx.SimpleMail.ios')
    assert.equal(headers['apns-push-type'], 'alert')
    const jwt = headers.authorization.slice(7)
    sessionJWT ??= jwt
    assert.equal(jwt, sessionJWT)
    const [head, claims, signature] = jwt.split('.')
    assert.equal(JSON.parse(Buffer.from(head, 'base64url')).alg, 'ES256')
    assert.ok(verify('sha256', Buffer.from(head + '.' + claims),
      { key: publicKey, dsaEncoding: 'ieee-p1363' }, Buffer.from(signature, 'base64url')))
    const req = new EventEmitter()
    req.destroy = () => req.emit('close')
    req.end = body => {
      count++
      payload = JSON.parse(body)
      assert.equal(headers['apns-collapse-id'], payload.message)
      if (!status) return // Exercise the provider deadline without a response.
      req.emit('response', { ':status': status })
      req.emit('data', JSON.stringify({ reason }))
      req.emit('end')
      req.emit('close')
    }
    return req
  }
  return session
})
let db
function open() {
  db = new DatabaseSync(tmp + '/state')
  return relay(db, config, send)
}
let handle = open()
const http = server((...args) => handle(...args))
http.listen(0, '127.0.0.1')
await once(http, 'listening')
async function post(path, auth, data) {
  const res = await fetch('http://127.0.0.1:' + http.address().port + path, {
    method: 'POST', headers: { authorization: 'Bearer ' + auth, 'content-type': 'application/json' },
    body: JSON.stringify(data)
  })
  return res.status
}
const bind = (revision, owner = account) => post('/device', phone, { revision, account: owner, environment, token: owner ? token : null })
const emit = () => post('/event', sender, { ...event, message: random() })
try {
  assert.equal(await post('/event', phone, event), 403)
  assert.equal(await post('/event', random(), event), 403)
  assert.equal(await post('/event', sender, { ...event, subject: 'sensitive' }), 400)
  assert.equal(await post('/event', sender, { ...event, account: other }), 400)
  assert.equal(await post('/device', phone, { revision: 1, account, environment: 'production', token }), 400)
  assert.equal(await bind(1), 204)
  token = random() + '11'
  assert.equal(await bind(2), 204)
  assert.equal(await bind(1), 409)
  assert.deepEqual((await Promise.all([post('/event', sender, event), post('/event', sender, event)])).sort(), [202, 409])
  assert.deepEqual(payload, { aps: { alert: '收到新邮件', sound: 'default', badge: 2 }, account, message, environment })
  writeFileSync(tmp + '/push.json', JSON.stringify(payload), { flag: 'wx' })
  db.close()
  handle = open()
  assert.equal(await post('/event', sender, event), 409)
  assert.equal(count, 1)
  status = 0
  const timed = { ...event, message: random() }
  const started = performance.now()
  assert.equal(await post('/event', sender, timed), 502)
  assert.ok(performance.now() - started >= 9900)
  assert.equal(await post('/event', sender, timed), 409)
  status = 503
  assert.equal(await emit(), 502)
  status = 403
  reason = 'Forbidden'
  assert.equal(await emit(), 502)
  status = 410
  reason = 'Unregistered'
  assert.equal(await emit(), 502)
  assert.equal(await emit(), 502)
  assert.equal(count, 5)
  assert.equal(await bind(3, other), 204)
  assert.equal(await emit(), 404)
  assert.equal(await bind(4, null), 204)
  assert.equal(await bind(3), 409)
  assert.equal(await emit(), 404)
  assert.equal(await bind(5), 204)
  db.prepare('UPDATE devices SET until=0').run()
  assert.equal(await emit(), 404)
  assert.equal(await bind(6), 204)
  delete config.clients[hash(phone)]
  db.close()
  handle = open()
  assert.equal(await emit(), 404)
  assert.equal(db.prepare('SELECT token FROM devices').get().token, null)
  assert.throws(() => relay(db, { ...config, environment: 'production' }, send))
  console.log('PASS relay authentication, JWT, APNs substitute, restart, timeout, invalidation, switch and revoke')
} finally {
  http.close()
  db.close()
}

const clock = Date.now
const devices = new DatabaseSync(':memory:')
try {
  const peer = random()
  const permit = () => ({ role: 'device', accounts: [account, other] })
  const clients = { ...config.clients, [hash(phone)]: permit(), [hash(peer)]: permit() }
  let now = clock(), sends = 0, revision = 0
  Date.now = () => now
  let finish, outcome = 'rejected'
  const route = relay(devices, { ...config, clients }, async device => {
    sends++
    if (device === token) return new Promise(resolve => { finish = resolve })
    if (outcome === 'unknown') throw Error()
    return outcome
  })
  const pair = (who, owner = account, value = token) => route('/device', 'Bearer ' + who,
    { account: owner, token: owner && value, environment, revision: ++revision })
  async function during(change, expected, result = 'rejected') {
    const request = { ...event, message: random() }
    const attempt = () => route('/event', 'Bearer ' + sender, request)
    finish = undefined
    const pending = attempt()
    assert.ok(finish)
    await change()
    finish(result)
    assert.equal(await pending, expected)
    const sent = sends
    assert.equal(await attempt(), 409)
    assert.equal(sends, sent)
  }
  const week = 7 * 86400000
  assert.equal(await pair(phone), 204)
  await during(() => { now += week - 1 }, 502)
  await during(() => { now++ }, 502)
  assert.equal(await pair(phone), 204)
  await during(async () => { now += week + 1; assert.equal(await pair(peer, other, random()), 204) }, 502)
  assert.equal(await pair(phone), 204)
  now += 100
  assert.equal(await pair(peer, account, random()), 204)
  await during(() => { now += week - 100 }, 502)
  assert.equal(await pair(phone), 204)
  await during(() => { now += week }, 502)
  assert.equal(await pair(phone), 204)
  assert.equal(await pair(peer, account, random()), 204)
  outcome = 'accepted'
  await during(() => {}, 202)
  outcome = 'unknown'
  await during(() => {}, 502)
  outcome = 'rejected'
  await during(() => { delete clients[hash(phone)] }, 502)
  clients[hash(phone)] = permit()
  await during(() => { clients[hash(peer)].accounts = [] }, 502)
  clients[hash(peer)] = permit()
  await during(async () => assert.equal(await pair(peer, null), 204), 502)
  await during(async () => assert.equal(await pair(phone, other), 204), 502)
  assert.equal(await pair(phone), 204)
  await during(async () => assert.equal(await pair(phone, account, random()), 204), 502, 'invalid')
  assert.ok(devices.prepare('SELECT token FROM devices WHERE id=?').get(hash(phone)).token)
  assert.equal(await pair(phone), 204)
  await during(() => {}, 502, 'invalid')
  assert.equal(devices.prepare('SELECT token FROM devices WHERE id=?').get(hash(phone)).token, null)
  console.log('PASS APNs lease, mixed devices, revocation, switch, rotation, logout and dedupe')
} finally {
  Date.now = clock
  devices.close()
}
