"""Create local backend/proxy credentials without replacing an existing CA."""
import argparse
import datetime as dt
import ipaddress
import ssl
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

DEFAULT_DIRECTORY = Path(__file__).resolve().parents[1] / 'server' / 'certs'
FILES = ('probe-ca.pem', 'probe-ca-key.pem', 'probe-server.pem',
         'probe-server-key.pem', 'proxy-server.pem', 'proxy-server-key.pem', 'ca-bundle.pem')


def private_bytes(key):
    return key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                             serialization.NoEncryption())


def validate(directory):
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


def provision(directory):
    existing = [name for name in FILES if (directory / name).exists()]
    if existing:
        if len(existing) != len(FILES):
            missing = ', '.join(name for name in FILES if name not in existing)
            raise FileExistsError(f'Partial certificate set; restore missing files: {missing}')
        validate(directory)
        print(f'Existing local certificates validated: {directory}')
        return

    now = dt.datetime.now(dt.timezone.utc)
    ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'XDefiant Revival Local CA')])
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
    for prefix, key in (('probe-server', rsa.generate_private_key(public_exponent=65537, key_size=2048)),
                        ('proxy-server', ec.generate_private_key(ec.SECP256R1()))):
        names = [x509.DNSName('localhost'), x509.IPAddress(ipaddress.ip_address('127.0.0.1'))]
        if prefix == 'probe-server':
            names.extend(x509.DNSName(host) for host in ('public-ubiservices.ubi.com', 'avatars.akamai-ubisoft.com'))
        leaf = (x509.CertificateBuilder()
                .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'localhost')]))
                .issuer_name(ca.subject).public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - dt.timedelta(days=1)).not_valid_after(now + dt.timedelta(days=365))
                .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
                .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False)
                .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), critical=False)
                .add_extension(x509.SubjectAlternativeName(names), critical=False)
                .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
                .sign(ca_key, hashes.SHA256()))
        files[f'{prefix}.pem'] = leaf.public_bytes(pem)
        files[f'{prefix}-key.pem'] = private_bytes(key)
    directory.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        # Exclusive creation also prevents overwrites by a concurrent invocation.
        with (directory / name).open('xb') as handle:
            handle.write(data)
    validate(directory)
    print(f'Created local backend/proxy certificates: {directory}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cert-dir', type=Path, default=DEFAULT_DIRECTORY)
    provision(parser.parse_args().cert_dir.resolve())
