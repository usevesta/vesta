//! Is the device genuine? (`matter.md`, section 7; the owner's decisions D3
//! and D4).
//!
//! A device proves it was made by a member who certified it: it signs a
//! fresh nonce and the PASE session's challenge with its Device Attestation
//! Certificate's key (DAC), and presents the DAC, its maker's intermediate
//! (PAI) and its Certification Declaration (CD), a statement the CSA signed.
//! [`verify`] checks all of it, nine checks, none skipped:
//!
//! 1. the nonce VESTA sent comes back in the attestation elements;
//! 2. the attestation signature, by the DAC's key, over the elements and the
//!    session's attestation challenge;
//! 3. the chain DAC → PAI → a PAA in [`Roots`], each signature (ECDSA P-256
//!    with SHA-256), each name linking to the next, basic constraints (the
//!    PAI a CA with a path length of 0 and not self-issued, the DAC saying
//!    it is not a CA) and key usage (the DAC signs, the PAI signs
//!    certificates). A root of the PAI's issuer's name whose signature does
//!    not hold is a failure; no root of that name, "not recognised";
//! 4. the vendor ids in the PAI (and the PAA when it has one) match the
//!    DAC's; the PAI's product id, when it has one, matches the DAC's;
//! 5. the CD: signed by one of the CSA's keys, never its test key; never a
//!    development-and-test declaration; its vendor and product ids matching
//!    the device's own (Basic Information) and its certificates', and its
//!    authorised PAA list when it has one (rs-matter's
//!    `CertificationElements::verify` and `validate`);
//! 6. the CSA's test vendor ids (`0xFFF1` to `0xFFF4`) refused, before a
//!    chain can be called merely "not recognised";
//! 7. the device's signature over its CSR ([`verify_nocsr`], when VESTA asks
//!    for its operational key), by the same DAC key;
//! 8. validity dates against the Hub's clock; a clock that is clearly wrong
//!    (earlier than this code was written) is said as such, never skipped;
//! 9. revocation: not checked yet (`matter.md`, "Not verified").
//!
//! The X.509 work is RustCrypto's (`x509-cert`, `p256`): nothing written by
//! hand. The roots VESTA trusts ship inside the app ([`Roots::production`],
//! refreshed at release from the CHIP SDK's mirror of the CSA's ledger): no
//! request to anything at run time.
//!
//! Tests with virtual devices allow the test material (the CHIP SDK's test
//! PAA, the CSA's test CD key, development declarations, test vendor ids)
//! through [`Policy::TestDevices`], only with the `test-support` feature.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use der::asn1::ObjectIdentifier;
use der::{Decode, Encode};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use rs_matter::cert::attest::cd::{
    CertificationElements, CertificationType, DeviceInfoForAttestation,
};
use rs_matter::crypto::Crypto;
use rs_matter::tlv::{FromTLV, OctetStr, TLVElement};
use x509_cert::Certificate;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectKeyIdentifier,
};

/// The roots the CSA approved, as the CHIP SDK mirrors them from the
/// ledger (`paa/production-roots.pem`, with the date and commit it was
/// taken at). Refreshed at each release by `paa/refresh.sh`.
const PRODUCTION_ROOTS: &str = include_str!("../paa/production-roots.pem");

/// Matter's vendor id attribute in a certificate's subject
/// (1.3.6.1.4.1.37244.2.1).
const OID_MATTER_VID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.4.1.37244.2.1");
/// Matter's product id attribute (1.3.6.1.4.1.37244.2.2).
const OID_MATTER_PID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.4.1.37244.2.2");
/// commonName.
const OID_COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
/// ecdsa-with-SHA256.
const OID_ECDSA_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
/// id-ecPublicKey.
const OID_EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
/// prime256v1.
const OID_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");

/// The CSA's test vendor ids.
const TEST_VENDOR_IDS: std::ops::RangeInclusive<u16> = 0xFFF1..=0xFFF4;

/// Before this, the Hub's clock is wrong (this code did not exist).
const CLOCK_FLOOR_UNIX_SECS: u64 = 1_795_000_000; // 2026-11-18

/// Attestation elements: tag 1 the CD, tag 2 the nonce.
const ELEMENTS_TAG_CD: u8 = 1;
const ELEMENTS_TAG_NONCE: u8 = 2;

/// What VESTA accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Real devices: the shipped roots, the CSA's real keys, no test
    /// material.
    Production,
    /// Virtual devices in tests: the test material is accepted too.
    #[cfg(feature = "test-support")]
    TestDevices,
}

impl Policy {
    fn allows_test_material(self) -> bool {
        match self {
            Self::Production => false,
            #[cfg(feature = "test-support")]
            Self::TestDevices => true,
        }
    }
}

/// One root VESTA trusts.
#[derive(Clone)]
struct Root {
    subject: Vec<u8>,
    key_id: Option<Vec<u8>>,
    key: VerifyingKey,
    vendor_id: Option<u16>,
    certificate: Certificate,
}

/// The roots VESTA trusts.
#[derive(Clone, Default)]
pub struct Roots {
    roots: Vec<Root>,
}

impl std::fmt::Debug for Roots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Roots")
            .field("count", &self.roots.len())
            .finish()
    }
}

impl Roots {
    /// The roots shipped with this version of VESTA.
    pub fn production() -> Self {
        Self::from_pem(PRODUCTION_ROOTS)
    }

    /// Roots from PEM text. A certificate that is not a usable P-256 root is
    /// left out (and said in the log), never trusted by mistake.
    pub fn from_pem(pem: &str) -> Self {
        let certificates = match Certificate::load_pem_chain(pem.as_bytes()) {
            Ok(certificates) => certificates,
            Err(error) => {
                tracing::error!(%error, "the shipped roots could not be read");
                Vec::new()
            }
        };
        let mut roots = Self::default();
        for certificate in certificates {
            if let Err(why) = roots.add_certificate(certificate) {
                tracing::warn!(why, "a root was left out");
            }
        }
        roots
    }

    /// Adds one root from DER (tests: the CHIP SDK's test PAA).
    pub fn add_der(&mut self, der: &[u8]) -> Result<(), &'static str> {
        let certificate = Certificate::from_der(der).map_err(|_| "not a certificate")?;
        self.add_certificate(certificate)
    }

    fn add_certificate(&mut self, certificate: Certificate) -> Result<(), &'static str> {
        let tbs = certificate.tbs_certificate();
        let key = public_key(&certificate)?;
        // A root signs itself.
        verify_signed_by(&certificate, &key)?;
        let constraints = basic_constraints(&certificate)?.ok_or("no basic constraints")?;
        if !constraints.ca {
            return Err("not a certificate authority");
        }
        self.roots.push(Root {
            subject: tbs.subject().to_der().map_err(|_| "subject")?,
            key_id: subject_key_id(&certificate)?,
            key,
            vendor_id: matter_id(&certificate, OID_MATTER_VID)?,
            certificate,
        });
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

/// What the device sent, and what it is checked against.
pub struct Evidence<'a> {
    /// The nonce VESTA sent in `AttestationRequest`.
    pub nonce: &'a [u8; 32],
    /// The PASE session's attestation challenge.
    pub challenge: &'a [u8],
    /// `AttestationResponse`'s elements and signature.
    pub elements: &'a [u8],
    pub signature: &'a [u8],
    /// `CertificateChainResponse` for the DAC and the PAI (DER).
    pub dac: &'a [u8],
    pub pai: &'a [u8],
    /// The device's Basic Information `VendorID` and `ProductID`.
    pub vendor_id: u16,
    pub product_id: u16,
    /// The Hub's clock.
    pub now: SystemTime,
}

/// What VESTA concluded.
#[derive(Debug, Clone)]
pub enum Verdict {
    /// Made by a certified member: every check passed.
    Verified(Genuine),
    /// Its chain ends at a root VESTA does not ship (a maker newer than this
    /// version, a hobby device). "Update VESTA and try again, or add it
    /// anyway" (D3).
    NotRecognised,
    /// A check failed outright: "This device didn't pass VESTA's check."
    Failed(Failure),
}

impl Verdict {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified(_))
    }
}

/// A device that passed: who made it, and its attestation key, which also
/// signs its CSR.
#[derive(Debug, Clone)]
pub struct Genuine {
    pub vendor_id: u16,
    pub product_id: u16,
    dac_key: VerifyingKey,
}

/// Why a device failed. Said in the log; the panel only says it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("the attestation elements cannot be read")]
    Elements,
    #[error("the nonce did not come back")]
    Nonce,
    #[error("a certificate cannot be read or is not P-256 with SHA-256")]
    Certificate,
    #[error("the attestation signature is wrong")]
    Signature,
    #[error("the certificate chain does not hold")]
    Chain,
    #[error("a certificate's basic constraints or key usage do not fit its place")]
    Usage,
    #[error("the vendor or product ids do not match")]
    Ids,
    #[error("a certificate is outside its validity dates")]
    Expired,
    #[error("the Hub's clock is wrong")]
    Clock,
    #[error("the certification declaration does not hold")]
    Declaration,
    #[error("test material, refused on a real device")]
    TestMaterial,
    #[error("the CSR's signature is wrong")]
    CsrSignature,
}

/// Every check of the module's list but the CSR's (see [`verify_nocsr`]).
pub fn verify<C: Crypto>(
    crypto: C,
    roots: &Roots,
    evidence: &Evidence<'_>,
    policy: Policy,
) -> Verdict {
    match check(crypto, roots, evidence, policy) {
        Ok(Some(genuine)) => Verdict::Verified(genuine),
        Ok(None) => Verdict::NotRecognised,
        Err(failure) => Verdict::Failed(failure),
    }
}

fn check<C: Crypto>(
    crypto: C,
    roots: &Roots,
    evidence: &Evidence<'_>,
    policy: Policy,
) -> Result<Option<Genuine>, Failure> {
    let test_ok = policy.allows_test_material();

    // 8: the clock first; nothing else can be judged without it.
    let now = evidence
        .now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Clock)?;
    if now.as_secs() < CLOCK_FLOOR_UNIX_SECS {
        return Err(Failure::Clock);
    }

    // 1: the nonce.
    let elements = TLVElement::new(evidence.elements);
    let structure = elements.structure().map_err(|_| Failure::Elements)?;
    let cd = OctetStr::from_tlv(
        &structure
            .ctx(ELEMENTS_TAG_CD)
            .map_err(|_| Failure::Elements)?,
    )
    .map_err(|_| Failure::Elements)?;
    let nonce = OctetStr::from_tlv(
        &structure
            .ctx(ELEMENTS_TAG_NONCE)
            .map_err(|_| Failure::Elements)?,
    )
    .map_err(|_| Failure::Elements)?;
    if nonce.0 != evidence.nonce {
        return Err(Failure::Nonce);
    }

    // 2: the attestation signature, by the DAC's key.
    let dac = Certificate::from_der(evidence.dac).map_err(|_| Failure::Certificate)?;
    let pai = Certificate::from_der(evidence.pai).map_err(|_| Failure::Certificate)?;
    let dac_key = public_key(&dac).map_err(|_| Failure::Certificate)?;
    let signature = Signature::from_slice(evidence.signature).map_err(|_| Failure::Signature)?;
    let mut signed = evidence.elements.to_vec();
    signed.extend_from_slice(evidence.challenge);
    dac_key
        .verify(&signed, &signature)
        .map_err(|_| Failure::Signature)?;

    // 3: the chain DAC -> PAI, and each one's place in it.
    let pai_key = public_key(&pai).map_err(|_| Failure::Certificate)?;
    verify_signed_by(&dac, &pai_key).map_err(|_| Failure::Chain)?;
    if name(&dac, true)? != name(&pai, false)? {
        return Err(Failure::Chain);
    }
    links(&dac, &pai)?;
    // A PAI issued by a root, never by itself (a root standing in for one).
    if name(&pai, true)? == name(&pai, false)? {
        return Err(Failure::Chain);
    }
    // The DAC says it is not a CA; the PAI says it is one whose path length
    // is 0, as the CHIP SDK requires.
    let dac_constraints = basic_constraints(&dac)
        .map_err(|_| Failure::Usage)?
        .ok_or(Failure::Usage)?;
    if dac_constraints.ca {
        return Err(Failure::Usage);
    }
    let pai_constraints = basic_constraints(&pai)
        .map_err(|_| Failure::Usage)?
        .ok_or(Failure::Usage)?;
    if !pai_constraints.ca || pai_constraints.path_len_constraint != Some(0) {
        return Err(Failure::Usage);
    }
    if !key_usage(&dac)?.contains(KeyUsages::DigitalSignature)
        || !key_usage(&pai)?.contains(KeyUsages::KeyCertSign)
    {
        return Err(Failure::Usage);
    }

    // 4: the vendor and product ids of the DAC and the PAI.
    let dac_vid = matter_id(&dac, OID_MATTER_VID)
        .map_err(|_| Failure::Ids)?
        .ok_or(Failure::Ids)?;
    let dac_pid = matter_id(&dac, OID_MATTER_PID)
        .map_err(|_| Failure::Ids)?
        .ok_or(Failure::Ids)?;
    let pai_vid = matter_id(&pai, OID_MATTER_VID)
        .map_err(|_| Failure::Ids)?
        .ok_or(Failure::Ids)?;
    let pai_pid = matter_id(&pai, OID_MATTER_PID).map_err(|_| Failure::Ids)?;
    if pai_vid != dac_vid || pai_pid.is_some_and(|pid| pid != dac_pid) {
        return Err(Failure::Ids);
    }

    // 6: test vendor ids, before anything can call it merely unknown.
    if !test_ok
        && [evidence.vendor_id, dac_vid, pai_vid]
            .iter()
            .any(|vid| TEST_VENDOR_IDS.contains(vid))
    {
        return Err(Failure::TestMaterial);
    }

    // 5: the certification declaration: signed by one of the CSA's keys
    // (never its test key on a real home), not a development one.
    let declaration =
        CertificationElements::verify(&crypto, cd.0, test_ok).map_err(|_| Failure::Declaration)?;
    if declaration.certification_type == CertificationType::DevelopmentAndTest && !test_ok {
        return Err(Failure::TestMaterial);
    }

    // 3: the root. A root of that name whose signature does not hold is a
    // forgery, not an unknown maker.
    let issuer = name(&pai, true)?;
    let named: Vec<&Root> = roots
        .roots
        .iter()
        .filter(|root| root.subject == issuer)
        .collect();
    let Some(root) = named
        .iter()
        .find(|root| verify_signed_by(&pai, &root.key).is_ok())
    else {
        return if named.is_empty() {
            Ok(None)
        } else {
            Err(Failure::Chain)
        };
    };
    links(&pai, &root.certificate)?;
    if root.vendor_id.is_some_and(|vid| vid != dac_vid) {
        return Err(Failure::Ids);
    }
    for certificate in [&dac, &pai, &root.certificate] {
        within_dates(certificate, now)?;
    }

    // 5: the declaration against the device and its chain.
    // A root without a 20-byte key id leaves zeros: a declaration that
    // names its authorised roots then fails, never passes.
    let mut paa_skid = [0u8; 20];
    if let Some(key_id) = &root.key_id
        && key_id.len() == paa_skid.len()
    {
        paa_skid.copy_from_slice(key_id);
    }
    declaration
        .validate(&DeviceInfoForAttestation {
            vendor_id: evidence.vendor_id,
            product_id: evidence.product_id,
            dac_vendor_id: dac_vid,
            dac_product_id: dac_pid,
            pai_vendor_id: pai_vid,
            pai_product_id: pai_pid.unwrap_or(0),
            paa_skid,
        })
        .map_err(|_| Failure::Declaration)?;

    Ok(Some(Genuine {
        vendor_id: evidence.vendor_id,
        product_id: evidence.product_id,
        dac_key,
    }))
}

/// 7: the device's signature over its CSR elements and the session's
/// challenge, by the key that passed attestation.
pub fn verify_nocsr(
    genuine: &Genuine,
    nocsr_elements: &[u8],
    signature: &[u8],
    challenge: &[u8],
) -> Result<(), Failure> {
    let signature = Signature::from_slice(signature).map_err(|_| Failure::CsrSignature)?;
    let mut signed = nocsr_elements.to_vec();
    signed.extend_from_slice(challenge);
    genuine
        .dac_key
        .verify(&signed, &signature)
        .map_err(|_| Failure::CsrSignature)
}

// ---- Certificates ----

/// The certificate's P-256 public key.
fn public_key(certificate: &Certificate) -> Result<VerifyingKey, &'static str> {
    let spki = certificate.tbs_certificate().subject_public_key_info();
    if spki.algorithm.oid != OID_EC_PUBLIC_KEY {
        return Err("not an elliptic curve key");
    }
    let curve: Option<ObjectIdentifier> = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|any| any.decode_as().ok());
    if curve != Some(OID_P256) {
        return Err("not P-256");
    }
    let bytes = spki
        .subject_public_key
        .as_bytes()
        .ok_or("the key is not whole bytes")?;
    VerifyingKey::from_sec1_bytes(bytes).map_err(|_| "not a P-256 point")
}

/// `certificate` was signed by `key` (ECDSA P-256 with SHA-256).
fn verify_signed_by(certificate: &Certificate, key: &VerifyingKey) -> Result<(), &'static str> {
    if certificate.signature_algorithm().oid != OID_ECDSA_SHA256
        || certificate.tbs_certificate().signature().oid != OID_ECDSA_SHA256
    {
        return Err("not ecdsa-with-SHA256");
    }
    let tbs = certificate
        .tbs_certificate()
        .to_der()
        .map_err(|_| "cannot encode")?;
    let signature = certificate
        .signature()
        .as_bytes()
        .ok_or("the signature is not whole bytes")?;
    let signature = Signature::from_der(signature).map_err(|_| "not an ECDSA signature")?;
    key.verify(&tbs, &signature)
        .map_err(|_| "a wrong signature")
}

fn name(certificate: &Certificate, issuer: bool) -> Result<Vec<u8>, Failure> {
    let tbs = certificate.tbs_certificate();
    let name = if issuer { tbs.issuer() } else { tbs.subject() };
    name.to_der().map_err(|_| Failure::Certificate)
}

/// The child names its issuer's key when both say which (AKID = SKID).
fn links(child: &Certificate, issuer: &Certificate) -> Result<(), Failure> {
    let akid = child
        .tbs_certificate()
        .get_extension::<AuthorityKeyIdentifier>()
        .map_err(|_| Failure::Chain)?
        .and_then(|(_, akid)| akid.key_identifier)
        .map(|id| id.as_bytes().to_vec());
    let skid = subject_key_id(issuer).map_err(|_| Failure::Chain)?;
    match (akid, skid) {
        (Some(akid), Some(skid)) if akid != skid => Err(Failure::Chain),
        _ => Ok(()),
    }
}

fn subject_key_id(certificate: &Certificate) -> Result<Option<Vec<u8>>, &'static str> {
    Ok(certificate
        .tbs_certificate()
        .get_extension::<SubjectKeyIdentifier>()
        .map_err(|_| "subject key identifier")?
        .map(|(_, skid)| skid.0.as_bytes().to_vec()))
}

fn basic_constraints(certificate: &Certificate) -> Result<Option<BasicConstraints>, &'static str> {
    Ok(certificate
        .tbs_certificate()
        .get_extension::<BasicConstraints>()
        .map_err(|_| "basic constraints")?
        .map(|(_, constraints)| constraints))
}

fn key_usage(certificate: &Certificate) -> Result<flagset::FlagSet<KeyUsages>, Failure> {
    Ok(certificate
        .tbs_certificate()
        .get_extension::<KeyUsage>()
        .map_err(|_| Failure::Usage)?
        .ok_or(Failure::Usage)?
        .1
        .0)
}

fn within_dates(certificate: &Certificate, now: Duration) -> Result<(), Failure> {
    let validity = certificate.tbs_certificate().validity();
    if now < validity.not_before.to_unix_duration() || now > validity.not_after.to_unix_duration() {
        return Err(Failure::Expired);
    }
    Ok(())
}

/// A Matter id (vendor or product) from the certificate's subject: four
/// hexadecimal digits, in a UTF8String or a PrintableString, as its own
/// attribute or, in certificates of the older form the Core spec still
/// allows, inside the common name (`Mvid:FFF1`, `Mpid:8000`).
fn matter_id(
    certificate: &Certificate,
    oid: ObjectIdentifier,
) -> Result<Option<u16>, &'static str> {
    let subject = certificate.tbs_certificate().subject();
    let mut given = subject.iter().filter(|attribute| attribute.oid == oid);
    if let Some(attribute) = given.next() {
        if given.next().is_some() {
            return Err("a Matter id given twice");
        }
        return hex_id(&text(&attribute.value)?).map(Some);
    }
    let marker = if oid == OID_MATTER_VID {
        "Mvid:"
    } else {
        "Mpid:"
    };
    for attribute in subject.iter() {
        if attribute.oid != OID_COMMON_NAME {
            continue;
        }
        let name = text(&attribute.value)?;
        let mut found = name.match_indices(marker);
        let Some((at, _)) = found.next() else {
            continue;
        };
        if found.next().is_some() {
            return Err("a Matter id given twice");
        }
        let digits = name
            .get(at + marker.len()..at + marker.len() + 4)
            .ok_or("a Matter id that is not four digits")?;
        return hex_id(digits).map(Some);
    }
    Ok(None)
}

fn text(value: &der::Any) -> Result<String, &'static str> {
    value
        .decode_as::<der::asn1::Utf8StringRef<'_>>()
        .map(|s| s.as_str().to_owned())
        .or_else(|_| {
            value
                .decode_as::<der::asn1::PrintableStringRef<'_>>()
                .map(|s| s.as_str().to_owned())
        })
        .map_err(|_| "a Matter id that is not text")
}

/// Four upper-case hexadecimal digits, as the Core spec writes them.
fn hex_id(digits: &str) -> Result<u16, &'static str> {
    if digits.len() != 4
        || !digits
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        return Err("a Matter id that is not four upper-case hexadecimal digits");
    }
    u16::from_str_radix(digits, 16).map_err(|_| "a Matter id that is not hexadecimal")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;
    use rs_matter::attest::DeviceAttestation;
    use rs_matter::dm::devices::test::{DAC_PRIVKEY, TEST_DEV_ATT};

    use super::*;

    const TEST_PAA: &[u8] = include_bytes!("../tests/support/data/Chip-Test-PAA-FFF1-Cert.der");
    /// The test device's Basic Information.
    const VID: u16 = 0xFFF1;
    const PID: u16 = 0x8001;

    fn crypto() -> impl Crypto {
        crate::controller::new_crypto().unwrap()
    }

    /// Attestation elements as a device writes them: the CD, the nonce and
    /// a timestamp.
    fn elements(cd: &[u8], nonce: &[u8; 32]) -> Vec<u8> {
        let mut out = vec![0x15, 0x31, ELEMENTS_TAG_CD];
        out.extend_from_slice(&u16::try_from(cd.len()).unwrap().to_le_bytes());
        out.extend_from_slice(cd);
        out.extend_from_slice(&[0x30, ELEMENTS_TAG_NONCE, 32]);
        out.extend_from_slice(nonce);
        out.extend_from_slice(&[0x26, 3, 0, 0, 0, 0, 0x18]);
        out
    }

    fn sign(message: &[u8]) -> Vec<u8> {
        let key = SigningKey::from_slice(DAC_PRIVKEY.access()).unwrap();
        let signature: Signature = key.sign(message);
        signature.to_bytes().to_vec()
    }

    struct Case {
        nonce: [u8; 32],
        challenge: Vec<u8>,
        elements: Vec<u8>,
        signature: Vec<u8>,
        dac: Vec<u8>,
        pai: Vec<u8>,
        vendor_id: u16,
        product_id: u16,
        now: SystemTime,
    }

    impl Case {
        /// What the test device would answer, as it answers it.
        fn genuine() -> Self {
            let nonce = [7u8; 32];
            let challenge = vec![9u8; 16];
            let elements = elements(TEST_DEV_ATT.cert_declaration(), &nonce);
            let mut signed = elements.clone();
            signed.extend_from_slice(&challenge);
            Self {
                nonce,
                signature: sign(&signed),
                challenge,
                elements,
                dac: TEST_DEV_ATT.dac().to_vec(),
                pai: TEST_DEV_ATT.pai().to_vec(),
                vendor_id: VID,
                product_id: PID,
                now: SystemTime::now(),
            }
        }

        fn verify(&self, roots: &Roots, policy: Policy) -> Verdict {
            verify(
                crypto(),
                roots,
                &Evidence {
                    nonce: &self.nonce,
                    challenge: &self.challenge,
                    elements: &self.elements,
                    signature: &self.signature,
                    dac: &self.dac,
                    pai: &self.pai,
                    vendor_id: self.vendor_id,
                    product_id: self.product_id,
                    now: self.now,
                },
                policy,
            )
        }
    }

    fn test_roots() -> Roots {
        let mut roots = Roots::default();
        roots.add_der(TEST_PAA).unwrap();
        roots
    }

    fn failed(verdict: Verdict) -> Failure {
        match verdict {
            Verdict::Failed(failure) => failure,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn every_shipped_root_is_read() {
        let pem = PRODUCTION_ROOTS.matches("BEGIN CERTIFICATE").count();
        assert!(pem > 50, "{pem}");
        assert_eq!(Roots::production().len(), pem);
    }

    /// Test credentials are a failure, never the gentler "not recognised",
    /// even where no shipped root matches.
    #[test]
    fn test_credentials_are_never_merely_unknown() {
        let failure = failed(Case::genuine().verify(&Roots::production(), Policy::Production));
        assert_eq!(failure, Failure::TestMaterial);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn a_chain_to_a_root_vesta_does_not_ship_is_not_recognised() {
        let verdict = Case::genuine().verify(&Roots::default(), Policy::TestDevices);
        assert!(matches!(verdict, Verdict::NotRecognised), "{verdict:?}");
    }

    #[test]
    fn test_material_is_refused_on_a_real_home_even_with_its_root() {
        let failure = failed(Case::genuine().verify(&test_roots(), Policy::Production));
        assert_eq!(failure, Failure::TestMaterial);
    }

    #[test]
    fn what_is_wrong_is_said_not_skipped() {
        let roots = test_roots();
        let policy = Policy::Production;

        let mut case = Case::genuine();
        case.nonce[0] ^= 1;
        assert_eq!(failed(case.verify(&roots, policy)), Failure::Nonce);

        let mut case = Case::genuine();
        case.signature[10] ^= 1;
        assert_eq!(failed(case.verify(&roots, policy)), Failure::Signature);

        // Another session's challenge: a replayed answer.
        let mut case = Case::genuine();
        case.challenge[0] ^= 1;
        assert_eq!(failed(case.verify(&roots, policy)), Failure::Signature);

        // The intermediate in the device's place.
        let mut case = Case::genuine();
        case.dac = case.pai.clone();
        assert!(matches!(case.verify(&roots, policy), Verdict::Failed(_)));

        let mut case = Case::genuine();
        case.now = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        assert_eq!(failed(case.verify(&roots, policy)), Failure::Clock);

        let mut case = Case::genuine();
        case.elements.truncate(10);
        assert!(matches!(case.verify(&roots, policy), Verdict::Failed(_)));
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn the_test_device_passes_with_the_test_policy_and_its_csr_is_checked() {
        let roots = test_roots();
        let verdict = Case::genuine().verify(&roots, Policy::TestDevices);
        let Verdict::Verified(genuine) = verdict else {
            panic!("{verdict:?}");
        };
        assert_eq!((genuine.vendor_id, genuine.product_id), (VID, PID));

        let nocsr = b"nocsr elements".to_vec();
        let challenge = [9u8; 16];
        let mut signed = nocsr.clone();
        signed.extend_from_slice(&challenge);
        let signature = sign(&signed);
        verify_nocsr(&genuine, &nocsr, &signature, &challenge).unwrap();
        assert_eq!(
            verify_nocsr(&genuine, &nocsr, &signature, &[0u8; 16]),
            Err(Failure::CsrSignature)
        );

        // Basic Information saying another product than its declaration.
        let mut case = Case::genuine();
        case.product_id = 0x1234;
        assert!(matches!(
            case.verify(&roots, Policy::TestDevices),
            Verdict::Failed(_)
        ));
    }

    #[test]
    fn ids_are_read_in_both_forms_the_spec_allows() {
        assert_eq!(hex_id("FFF1"), Ok(0xFFF1));
        assert!(hex_id("fff1").is_err());
        assert!(hex_id("FFF").is_err());
        let dac = Certificate::from_der(TEST_DEV_ATT.dac()).unwrap();
        assert_eq!(matter_id(&dac, OID_MATTER_VID), Ok(Some(VID)));
        assert_eq!(matter_id(&dac, OID_MATTER_PID), Ok(Some(PID)));
        // The CHIP SDK's test DAC in the older form: "Mvid:FFF2 Mpid:8003"
        // in its common name.
        let older = Certificate::from_der(include_bytes!(
            "../tests/support/data/Chip-Test-DAC-FFF2-8003-0018-FB-Cert.der"
        ))
        .unwrap();
        assert_eq!(matter_id(&older, OID_MATTER_VID), Ok(Some(0xFFF2)));
        assert_eq!(matter_id(&older, OID_MATTER_PID), Ok(Some(0x8003)));
    }
}
