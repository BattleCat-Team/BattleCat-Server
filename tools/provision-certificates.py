"""Create local backend/proxy TLS credentials.

Two modes, selected by --mode or the BATTLECAT_TLS environment variable:
- insecure (default): self-signed server certificates only. The client does not verify them, so
  there is no CA to manage and no client trust bundle.
- own-ca: a local CA plus CA-signed server certificates and a bundle the client verifies against.
"""
import argparse
import datetime as dt
import ipaddress
import os
import ssl
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

DEFAULT_DIRECTORY = Path(__file__).resolve().parents[1] / 'server' / 'certs'
OWN_CA_FILES = ('probe-ca.pem', 'probe-ca-key.pem', 'probe-server.pem',
                'probe-server-key.pem', 'proxy-server.pem', 'proxy-server-key.pem', 'ca-bundle.pem')
INSECURE_FILES = ('probe-server.pem', 'probe-server-key.pem', 'proxy-server.pem', 'proxy-server-key.pem')
MODES = ('insecure', 'own-ca')


def default_mode():
    return 'own-ca' if os.environ.get('BATTLECAT_TLS') == 'own-ca' else 'insecure'


def files_for(mode):
    return OWN_CA_FILES if mode == 'own-ca' else INSECURE_FILES


def private_bytes(key):
    return key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                             serialization.NoEncryption())


def server_names(prefix):
    names = [x509.DNSName('localhost'), x509.IPAddress(ipaddress.ip_address('127.0.0.1'))]
    if prefix == 'probe-server':
        names.extend(x509.DNSName(host) for host in ('public-ubiservices.ubi.com', 'avatars.akamai-ubisoft.com'))
    return names


def server_key(prefix):
    return (rsa.generate_private_key(public_exponent=65537, key_size=2048) if prefix == 'probe-server'
            else ec.generate_private_key(ec.SECP256R1()))


def validate(directory, mode):
    if mode == 'own-ca':
        # The CA's private key must match too: it provisions the client's TLS files.
        ca = x509.load_pem_x509_certificate((directory / 'probe-ca.pem').read_bytes())
        key = serialization.load_pem_private_key((directory / 'probe-ca-key.pem').read_bytes(), None)
        encoding = (serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
        if ca.public_key().public_bytes(*encoding) != key.public_key().public_bytes(*encoding):
            raise ValueError('Local CA certificate and key do not match')
        ssl.create_default_context(cafile=str(directory / 'ca-bundle.pem'))
    for prefix in ('probe-server', 'proxy-server'):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(directory / f'{prefix}.pem'), str(directory / f'{prefix}-key.pem'))


def insecure_files():
    now = dt.datetime.now(dt.timezone.utc)
    files = {}
    for prefix in ('probe-server', 'proxy-server'):
        key = server_key(prefix)
        subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'localhost')])
        cert = (x509.CertificateBuilder().subject_name(subject).issuer_name(subject)
                .public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - dt.timedelta(days=1)).not_valid_after(now + dt.timedelta(days=365))
                .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
                .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False)
                .add_extension(x509.SubjectAlternativeName(server_names(prefix)), critical=False)
                .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
                .sign(key, hashes.SHA256()))
        files[f'{prefix}.pem'] = cert.public_bytes(serialization.Encoding.PEM)
        files[f'{prefix}-key.pem'] = private_bytes(key)
    return files


def own_ca_files():
    now = dt.datetime.now(dt.timezone.utc)
    ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'BattleCat Local CA')])
    ca = (x509.CertificateBuilder().subject_name(subject).issuer_name(subject)
          .public_key(ca_key.public_key()).serial_number(x509.random_serial_number())
          .not_valid_before(now - dt.timedelta(days=1)).not_valid_after(now + dt.timedelta(days=3650))
          .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
          .add_extension(x509.SubjectKeyIdentifier.from_public_key(ca_key.public_key()), critical=False)
          .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), critical=False)
          .add_extension(x509.KeyUsage(True, False, False, False, False, True, True, None, None), critical=True)
          .sign(ca_key, hashes.SHA256()))
    pem = serialization.Encoding.PEM
    files = {'probe-ca.pem': ca.public_bytes(pem), 'probe-ca-key.pem': private_bytes(ca_key),
             'ca-bundle.pem': ca.public_bytes(pem)}
    for prefix in ('probe-server', 'proxy-server'):
        key = server_key(prefix)
        leaf = (x509.CertificateBuilder()
                .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'localhost')]))
                .issuer_name(ca.subject).public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - dt.timedelta(days=1)).not_valid_after(now + dt.timedelta(days=365))
                .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
                .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False)
                .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), critical=False)
                .add_extension(x509.SubjectAlternativeName(server_names(prefix)), critical=False)
                .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
                .sign(ca_key, hashes.SHA256()))
        files[f'{prefix}.pem'] = leaf.public_bytes(pem)
        files[f'{prefix}-key.pem'] = private_bytes(key)
    return files


def provision(directory, mode):
    names = files_for(mode)
    existing = [name for name in names if (directory / name).exists()]
    if existing:
        if len(existing) != len(names):
            missing = ', '.join(name for name in names if name not in existing)
            raise FileExistsError(f'Partial certificate set; restore missing files: {missing}')
        validate(directory, mode)
        print(f'Existing local certificates validated ({mode}): {directory}')
        return
    files = own_ca_files() if mode == 'own-ca' else insecure_files()
    directory.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        # Exclusive creation also prevents overwrites by a concurrent invocation.
        with (directory / name).open('xb') as handle:
            handle.write(data)
    validate(directory, mode)
    print(f'Created local backend/proxy certificates ({mode}): {directory}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cert-dir', type=Path, default=DEFAULT_DIRECTORY)
    parser.add_argument('--mode', choices=MODES, default=default_mode())
    args = parser.parse_args()
    provision(args.cert_dir.resolve(), args.mode)
