//! What `net.mqvi.app.Vault` declares as its native methods.
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JByteArray, JClass, JString};
use jni::{EnvUnowned, jni_mangle};
use zeroize::Zeroizing;

/// Null, or an error text.
#[jni_mangle("net.mqvi.app.Vault")]
pub fn native_open<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    path: JString<'local>,
    key: JByteArray<'local>,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let key = Zeroizing::new(env.convert_byte_array(&key)?);
        let opened = match key.as_slice().try_into() {
            Ok(key) => crate::open(&path.try_to_string(env)?, key),
            Err(_) => Err("invalid_vault_key".into()),
        };
        match opened {
            Ok(()) => Ok(JString::null()),
            Err(code) => env.new_string(code),
        }
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[jni_mangle("net.mqvi.app.Vault")]
pub fn native_call<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    path: JString<'local>,
    request: JString<'local>,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let path = path.try_to_string(env)?;
        let request = Zeroizing::new(request.try_to_string(env)?);
        env.new_string(crate::call(&path, &request))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[jni_mangle("net.mqvi.app.Vault")]
pub fn native_work<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    request: JString<'local>,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let request = Zeroizing::new(request.try_to_string(env)?);
        env.new_string(crate::work(&request))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
