#!/usr/bin/env bash
# Make dove's self-signed code signing certificate, once, for releases without a Developer ID.
#   self-signed-certificate.sh <out-dir>
# Writes <out-dir>/dove-self-signed.p12 and prints the two release secrets to set:
#   MACOS_SELF_SIGNED_CERTIFICATE           base64 of the .p12
#   MACOS_SELF_SIGNED_CERTIFICATE_PASSWORD  its password
#
# Why: macOS remembers a permission (Microphone, Accessibility, Screen Recording, Full Disk
# Access) against the app's designated requirement. An ad-hoc signature's requirement is the
# build's own hash, so every update, and every reinstall, is a new app to macOS. Signed with the
# same certificate, every build's requirement is `identifier "io.github.doveide.dove" and
# certificate root = H"<this certificate>"`, so permissions given once stay given. Nobody has to
# trust the certificate for that; Gatekeeper still treats the app as unnotarized, as before.
#
# Keep the .p12 and its password: a new certificate means everyone grants the permissions again.
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <out-dir>" >&2
    exit 2
fi
out="$1"
mkdir -p "$out"
p12="$out/dove-self-signed.p12"
if [[ -e "$p12" ]]; then
    echo "$p12 already exists; keep using it, or move it away first" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat >"$work/cert.cnf" <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = dove self-signed
O = doveide
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
subjectKeyIdentifier = hash
EOF
password="$(uuidgen)"
# The system's LibreSSL: its .p12 is one `security import` reads (OpenSSL 3's default
# encryption is not).
/usr/bin/openssl req -x509 -newkey rsa:3072 -nodes -days 7300 -config "$work/cert.cnf" \
    -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -name "dove self-signed" -inkey "$work/key.pem" -in "$work/cert.pem" \
    -passout "pass:$password" -out "$p12"
chmod 600 "$p12"

echo "Wrote $p12 (valid for 20 years). Set the release secrets with:"
echo "  base64 -i '$p12' | gh secret set MACOS_SELF_SIGNED_CERTIFICATE --repo doveide/dove"
echo "  gh secret set MACOS_SELF_SIGNED_CERTIFICATE_PASSWORD --repo doveide/dove --body '$password'"
