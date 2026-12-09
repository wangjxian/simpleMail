#!/bin/sh
set -eu
cd "$(dirname "$0")"
fixture=$(mktemp -d)
container=
cleanup() {
    if [ -n "$container" ]; then docker rm -f "$container" >/dev/null; fi
    rm -rf "$fixture"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=SimpleMail-Test-CA \
    -addext basicConstraints=critical,CA:TRUE -keyout "$fixture/ca.key" -out "$fixture/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=localhost \
    -keyout "$fixture/server.key" -out "$fixture/server.csr" 2>/dev/null
printf 'subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > "$fixture/extensions"
openssl x509 -req -days 1 -in "$fixture/server.csr" -CA "$fixture/ca.pem" -CAkey "$fixture/ca.key" \
    -CAcreateserial -extfile "$fixture/extensions" -out "$fixture/server.pem" 2>/dev/null
openssl pkcs12 -export -inkey "$fixture/server.key" -in "$fixture/server.pem" -certfile "$fixture/ca.pem" \
    -passout pass:changeit -out "$fixture/server.p12"
chmod 644 "$fixture/server.p12"
SM_TEST_PASSWORD=$(openssl rand -hex 12)
export SM_TEST_PASSWORD
container=$(docker run -d -p 127.0.0.1::3025 -p 127.0.0.1::3143 \
    -v "$fixture/server.p12:/home/greenmail/test.p12:ro" \
    -e "GREENMAIL_OPTS=-Dgreenmail.setup.test.smtp -Dgreenmail.setup.test.imap -Dgreenmail.setup.starttlsenabled -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.tls.keystore.file=/home/greenmail/test.p12 -Dgreenmail.tls.keystore.password=changeit -Dgreenmail.users.login=email -Dgreenmail.users=m1:$SM_TEST_PASSWORD@example.test,m2:$SM_TEST_PASSWORD@example.test,m22:$SM_TEST_PASSWORD@example.test,m23:$SM_TEST_PASSWORD@example.test,m23bcc:$SM_TEST_PASSWORD@example.test,m23draft:$SM_TEST_PASSWORD@example.test,m23notify:$SM_TEST_PASSWORD@example.test,m23sent:$SM_TEST_PASSWORD@example.test,m31:$SM_TEST_PASSWORD@example.test,m32:$SM_TEST_PASSWORD@example.test" \
    greenmail/standalone:2.1.17)
SM_TEST_SMTP=$(docker port "$container" 3025/tcp | cut -d: -f2)
SM_TEST_IMAP=$(docker port "$container" 3143/tcp | cut -d: -f2)
SM_TEST_CA=$fixture/ca.pem
export SM_TEST_SMTP SM_TEST_IMAP SM_TEST_CA
smtp_ready() {
    case "$(printf 'QUIT\r\n' | nc -w 1 127.0.0.1 "$SM_TEST_SMTP" | head -n 1)" in
        '220 '*) return 0 ;;
        *) return 1 ;;
    esac
}
imap_ready() {
    case "$(printf 'A0001 LOGOUT\r\n' | nc -w 1 127.0.0.1 "$SM_TEST_IMAP" | head -n 1)" in
        '* OK '*) return 0 ;;
        *) return 1 ;;
    esac
}
remaining=40
while ! smtp_ready || ! imap_ready; do
    remaining=$((remaining - 1))
    if [ "$remaining" -eq 0 ]; then
        printf 'GreenMail did not send SMTP and IMAP greetings\n' >&2
        exit 1
    fi
    sleep 1
done
cargo test --locked -p simplemail-proto --lib greenmail_ -- --ignored
