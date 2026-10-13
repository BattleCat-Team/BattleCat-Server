import datetime as dt
import ssl
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

FILES = ('servercert.pem', 'clientcert.pem', 'clientkey.pem')

def provision_client(certs: Path, ca_dir: Path):
    if any((certs / name).exists() for name in FILES):
        raise FileExistsError('Refusing to overwrite existing client TLS files')
    ca = x509.load_pem_x509_certificate((ca_dir / 'probe-ca.pem').read_bytes())
    ca_key = serialization.load_pem_private_key((ca_dir / 'probe-ca-key.pem').read_bytes(), None)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    now = dt.datetime.now(dt.timezone.utc)
    cert = (x509.CertificateBuilder()
            .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'XDefiant Revival Local Client')]))
            .issuer_name(ca.subject).public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - dt.timedelta(days=1)).not_valid_after(now + dt.timedelta(days=365))
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.CLIENT_AUTH]), critical=False)
            .sign(ca_key, hashes.SHA256()))
    certs.mkdir(parents=True, exist_ok=True)
    data = (ca.public_bytes(serialization.Encoding.PEM), cert.public_bytes(serialization.Encoding.PEM),
            key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                              serialization.BestAvailableEncryption(b'1234')))
    for name, contents in zip(FILES, data):
        with (certs / name).open('xb') as handle:
            handle.write(contents)
    context = ssl.create_default_context(cafile=str(certs / 'servercert.pem'))
    context.load_cert_chain(str(certs / 'clientcert.pem'), str(certs / 'clientkey.pem'), password='1234')
