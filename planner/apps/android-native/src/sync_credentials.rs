use super::Result;
use jni::{
    objects::{JByteArray, JObject, JValue},
    JNIEnv,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use url::Url;
use zeroize::Zeroizing;

const MAX_CA: usize = 128 * 1024;
const MAX_FILE: usize = 256 * 1024;
const ALIAS: &str = "org.misterreds.dayvector.sync.v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sealed {
    version: u8,
    pub origin: String,
    pub ca: String,
    iv: Vec<u8>,
    encrypted_token: Vec<u8>,
}

fn https_origin(raw: &str) -> Result<String> {
    if raw.len() > 1024 {
        return Err("Слишком длинный адрес.".into());
    }
    let url = Url::parse(raw.trim()).map_err(|_| "Нужен адрес https://сервера.")?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
        || url.cannot_be_a_base()
    {
        return Err("Укажи только HTTPS-адрес и, если нужен, порт.".into());
    }
    Ok(url.origin().ascii_serialization())
}

impl Sealed {
    pub fn read(path: &Path) -> Result<Option<Self>> {
        Self::load(path, 1024)
    }
    fn load(path: &Path, max: usize) -> Result<Option<Self>> {
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut data = Vec::new();
        file.take((MAX_FILE + 1) as u64).read_to_end(&mut data)?;
        if data.len() > MAX_FILE {
            return Err("Некорректная запись подключения.".into());
        }
        let value: Self = serde_json::from_slice(&data)?;
        if value.version != 1
            || value.origin != https_origin(&value.origin)?
            || value.ca.len() > MAX_CA
            || value.iv.len() != 12
            || !(30..=max).contains(&value.encrypted_token.len())
        {
            return Err("Некорректная запись подключения.".into());
        }
        Ok(Some(value))
    }

    pub fn save(
        env: &mut JNIEnv<'_>,
        path: &Path,
        origin: &str,
        ca: &str,
        token: Zeroizing<String>,
    ) -> Result<Self> {
        let origin = https_origin(origin)?;
        let ca = ca.trim();
        if ca.len() > MAX_CA || (!ca.is_empty() && !ca.contains("-----BEGIN CERTIFICATE-----")) {
            return Err("Свой CA нужен в виде PEM-сертификата.".into());
        }
        let plain = token.trim().as_bytes();
        if !(20..=768).contains(&plain.len())
            || !plain.starts_with(b"dv1.")
            || !plain
                .iter()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'_' | b'-'))
        {
            return Err("Вставь токен реплики DayVector.".into());
        }
        if Self::read(path)?.is_some_and(|x| x.origin != origin) {
            return Err(
                "Смена сервера пока заблокирована: очередь привязана к прежнему адресу.".into(),
            );
        }
        Self::seal(env, path, origin, ca, plain, ALIAS)
    }
    // A distinct Keystore key and authenticated purpose. No URL is contacted.
    const FOLDER: &'static str = "org.misterreds.dayvector.folder.v1";
    pub fn save_folder(env:&mut JNIEnv,path:&Path,plain:&[u8])->Result<()>{
        Self::seal(env,path,"https://folder.dayvector.invalid".into(),"",plain,Self::FOLDER)?;
        Ok(())
    }
    pub fn read_folder(env:&mut JNIEnv,path:&Path)->Result<Zeroizing<String>>{
        let value=Self::load(path,MAX_FILE)?.ok_or("Папка отключена.")?;
        Ok(Zeroizing::new(value.open(env,Self::FOLDER)?))
    }
    const CHAT: &'static str = "org.misterreds.dayvector.chat.v1";
    pub fn save_chat(env: &mut JNIEnv, path: &Path, plain: &[u8]) -> Result<()> {
        Self::seal(
            env,
            path,
            "https://api.openai.com".into(),
            "",
            plain,
            Self::CHAT,
        )?;
        Ok(())
    }
    pub fn read_chat(env: &mut JNIEnv, path: &Path) -> Result<Option<Zeroizing<String>>> {
        Self::load(path, MAX_FILE)?
            .map(|v| v.open(env, Self::CHAT).map(Zeroizing::new))
            .transpose()
    }
    fn seal(
        env: &mut JNIEnv,
        path: &Path,
        origin: String,
        ca: &str,
        plain: &[u8],
        alias: &str,
    ) -> Result<Self> {
        let mut sealed = Self {
            version: 1,
            origin,
            ca: ca.into(),
            iv: Vec::new(),
            encrypted_token: Vec::new(),
        };
        let key = key(env, true, alias)?;
        let cipher = cipher(env)?;
        env.call_method(
            &cipher,
            "init",
            "(ILjava/security/Key;)V",
            &[JValue::Int(1), JValue::Object(&key)],
        )?;
        apply_aad(env, &cipher, &sealed)?;
        sealed.encrypted_token = one_shot(env, &cipher, plain)?;
        let iv = JByteArray::from(env.call_method(&cipher, "getIV", "()[B", &[])?.l()?);
        sealed.iv = env.convert_byte_array(iv)?;
        if sealed.iv.len() != 12 {
            return Err("Android не выдал корректный IV.".into());
        }
        let output = serde_json::to_vec(&sealed)?;
        if output.len() > MAX_FILE {
            return Err("Слишком большой сертификат.".into());
        }
        let temp = path.with_extension("saving");
        // A prior interrupted save does not replace the last valid record.
        let _ = fs::remove_file(&temp);
        let result = (|| -> Result<()> {
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&temp)?;
            f.write_all(&output)?;
            f.sync_all()?;
            fs::rename(&temp, path)?;
            if let Some(dir) = path.parent() {
                File::open(dir)?.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?;
        Ok(sealed)
    }

    pub fn decrypt(&self, env: &mut JNIEnv<'_>) -> Result<String> {
        self.open(env, ALIAS)
    }
    fn open(&self, env: &mut JNIEnv, alias: &str) -> Result<String> {
        let key = key(env, false, alias)?;
        let cipher = cipher(env)?;
        let iv = env.byte_array_from_slice(&self.iv)?;
        let spec = env.new_object(
            "javax/crypto/spec/GCMParameterSpec",
            "(I[B)V",
            &[JValue::Int(128), JValue::Object(iv.as_ref())],
        )?;
        env.call_method(
            &cipher,
            "init",
            "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
            &[JValue::Int(2), JValue::Object(&key), JValue::Object(&spec)],
        )?;
        apply_aad(env, &cipher, self)?;
        Ok(String::from_utf8(one_shot(
            env,
            &cipher,
            &self.encrypted_token,
        )?)?)
    }
}

fn apply_aad(env: &mut JNIEnv<'_>, cipher: &JObject<'_>, stored: &Sealed) -> Result<()> {
    let mut aad = b"DayVector sync token v1\0".to_vec();
    aad.extend_from_slice(stored.origin.as_bytes());
    aad.push(0);
    aad.extend_from_slice(stored.ca.as_bytes());
    let aad = env.byte_array_from_slice(&aad)?;
    env.call_method(
        cipher,
        "updateAAD",
        "([B)V",
        &[JValue::Object(aad.as_ref())],
    )?;
    Ok(())
}
fn one_shot(env: &mut JNIEnv<'_>, cipher: &JObject<'_>, input: &[u8]) -> Result<Vec<u8>> {
    let bytes = env.byte_array_from_slice(input)?;
    let result = env.call_method(
        cipher,
        "doFinal",
        "([B)[B",
        &[JValue::Object(bytes.as_ref())],
    );
    // Clear the temporary Java array whether doFinal succeeded or not.
    if !env.exception_check().unwrap_or(true) {
        let _ = env.set_byte_array_region(&bytes, 0, &vec![0; input.len()]);
    }
    let output = JByteArray::from(result?.l()?);
    let out = env.convert_byte_array(&output)?;
    let _ = env.set_byte_array_region(&output, 0, &vec![0; out.len()]);
    Ok(out)
}
fn cipher<'a>(env: &mut JNIEnv<'a>) -> Result<JObject<'a>> {
    let transformation = env.new_string("AES/GCM/NoPadding")?;
    Ok(env
        .call_static_method(
            "javax/crypto/Cipher",
            "getInstance",
            "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
            &[JValue::Object(transformation.as_ref())],
        )?
        .l()?)
}
fn key<'a>(env: &mut JNIEnv<'a>, generate: bool, name: &str) -> Result<JObject<'a>> {
    let provider = env.new_string("AndroidKeyStore")?;
    let alias = env.new_string(name)?;
    let ks = env
        .call_static_method(
            "java/security/KeyStore",
            "getInstance",
            "(Ljava/lang/String;)Ljava/security/KeyStore;",
            &[JValue::Object(provider.as_ref())],
        )?
        .l()?;
    env.call_method(
        &ks,
        "load",
        "(Ljava/security/KeyStore$LoadStoreParameter;)V",
        &[JValue::Object(&JObject::null())],
    )?;
    let got = env
        .call_method(
            &ks,
            "getKey",
            "(Ljava/lang/String;[C)Ljava/security/Key;",
            &[
                JValue::Object(alias.as_ref()),
                JValue::Object(&JObject::null()),
            ],
        )?
        .l()?;
    if !got.is_null() {
        return Ok(got);
    }
    if !generate {
        return Err("Ключ Android Keystore недоступен.".into());
    }
    let algorithm = env.new_string("AES")?;
    let generator = env
        .call_static_method(
            "javax/crypto/KeyGenerator",
            "getInstance",
            "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
            &[
                JValue::Object(algorithm.as_ref()),
                JValue::Object(provider.as_ref()),
            ],
        )?
        .l()?;
    let builder = env.new_object(
        "android/security/keystore/KeyGenParameterSpec$Builder",
        "(Ljava/lang/String;I)V",
        &[JValue::Object(alias.as_ref()), JValue::Int(3)],
    )?;
    let call = "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;";
    let gcm = env.new_string("GCM")?;
    let modes = env.new_object_array(1, "java/lang/String", gcm)?;
    env.call_method(
        &builder,
        "setBlockModes",
        call,
        &[JValue::Object(modes.as_ref())],
    )?;
    let none = env.new_string("NoPadding")?;
    let padding = env.new_object_array(1, "java/lang/String", none)?;
    env.call_method(
        &builder,
        "setEncryptionPaddings",
        call,
        &[JValue::Object(padding.as_ref())],
    )?;
    env.call_method(
        &builder,
        "setKeySize",
        "(I)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
        &[JValue::Int(256)],
    )?;
    let spec = env
        .call_method(
            &builder,
            "build",
            "()Landroid/security/keystore/KeyGenParameterSpec;",
            &[],
        )?
        .l()?;
    env.call_method(
        &generator,
        "init",
        "(Ljava/security/spec/AlgorithmParameterSpec;)V",
        &[JValue::Object(&spec)],
    )?;
    Ok(env
        .call_method(&generator, "generateKey", "()Ljavax/crypto/SecretKey;", &[])?
        .l()?)
}
