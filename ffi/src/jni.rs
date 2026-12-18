//! Wejście dla Javy 17–21 przez JNI (`JniCalls.java`); Java 22+ woła [`jd_call`] przez FFM (`FfmCalls.java`).
//!
//! JNI nie umie wołać zwykłych funkcji C: metoda natywna dostaje uchwyty do obiektów Javy i musi je przepisać sama, przez tablicę
//! funkcji JVM (`JNIEnv`). Dlatego są tu tylko dwie małe metody, które kopiują tablice bajtów w obie strony. Jednocześnie nic
//! z Javy nie zostaje przypięte na czas działania silnika, więc długa instrukcja nie wstrzymuje odśmiecania.
//!
//! Z całej tablicy `JNIEnv` (ponad 230 funkcji) potrzeba trzech, więc zamiast osobnej biblioteki są numery ze specyfikacji JNI
//! („Interface Function Table”); ta tablica nigdy się nie zmienia, nowe funkcje są dopisywane na końcu.

// nazwy `Java_<pakiet>_<klasa>_<metoda>` narzuca JNI: po nich JVM szuka funkcji w bibliotece
#![allow(non_snake_case)]

use std::ffi::c_void;

use crate::wire::sql_error;
use crate::{jd_call, jd_free, reply};

/// Uchwyt do obiektu Javy ważny do końca wywołania; null w Javie = null tutaj.
type Object = *mut c_void;

/// `JNIEnv`: wskaźnik na tablicę funkcji, inny w każdym wątku.
type Env = *mut *const *const c_void;

const NEW_BYTE_ARRAY: usize = 176;
const GET_BYTE_ARRAY_REGION: usize = 200;
const SET_BYTE_ARRAY_REGION: usize = 208;

type NewByteArray = unsafe extern "system" fn(Env, i32) -> Object;
type GetByteArrayRegion = unsafe extern "system" fn(Env, Object, i32, i32, *mut u8);
type SetByteArrayRegion = unsafe extern "system" fn(Env, Object, i32, i32, *const u8);

/// Funkcja JVM o numerze `index`.
///
/// # Safety
/// `env` pochodzi z trwającego wywołania JNI, a `F` to typ funkcji o tym numerze ze specyfikacji.
unsafe fn function<F: Copy>(env: Env, index: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    // SAFETY: tablica ma co najmniej 229 wpisów (JNI 1.2), a wskaźnik na funkcję ma rozmiar zwykłego wskaźnika
    unsafe { std::mem::transmute_copy(&*(*env).add(index)) }
}

/// Kopia tablicy `byte[]`. Długość podaje Java: każde pytanie do JVM kosztuje kilkadziesiąt nanosekund.
///
/// # Safety
/// `env` jak w [`function`], `array` to `byte[]` z tego samego wywołania (przy `len == 0` dowolna, także null).
unsafe fn copy_in(env: Env, array: Object, len: i32) -> Vec<u8> {
    if len <= 0 || array.is_null() {
        return Vec::new();
    }
    let mut copy = vec![0; len as usize];
    // SAFETY: bufor ma `len` bajtów; gdyby tablica była krótsza, JVM sama to sprawdza i zgłasza wyjątek, nic nie kopiując
    unsafe { function::<GetByteArrayRegion>(env, GET_BYTE_ARRAY_REGION)(env, array, 0, len, copy.as_mut_ptr()) };
    copy
}

/// [`jd_call`] dla JNI. Zwraca całą odpowiedź (`[status][treść]`) jako `byte[]`; null = brak pamięci w JVM (wyjątek już czeka).
///
/// # Safety
/// Woła tylko JVM, jako metodę `JniCalls.call`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn Java_io_github_ashkanpotasu_jadeite_JniCalls_call(
    env: Env,
    _class: Object,
    function_id: i32,
    handle: i64,
    first: Object,
    first_len: i32,
    second: Object,
    second_len: i32,
    a: i32,
    b: i32,
    c: i64,
    d: i64,
) -> Object {
    // SAFETY: argumenty z JVM zgodne z deklaracją metody; kopie żyją do końca wywołania, a bufor odpowiedzi jest zwalniany raz
    unsafe {
        let first = copy_in(env, first, first_len);
        let second = copy_in(env, second, second_len);
        let mut len = 0usize;
        let mut ptr = jd_call(
            function_id as u32,
            handle as u64,
            first.as_ptr(),
            first.len(),
            second.as_ptr(),
            second.len(),
            a as u32,
            b as u32,
            c as u64,
            d as u64,
            &mut len,
        );
        if i32::try_from(len).is_err() {
            jd_free(ptr, len);
            ptr = reply(&mut len, |_| Err(sql_error("54000", "the result is larger than a Java array can hold (2 GB)")));
        }
        let array = function::<NewByteArray>(env, NEW_BYTE_ARRAY)(env, len as i32);
        if !array.is_null() {
            function::<SetByteArrayRegion>(env, SET_BYTE_ARRAY_REGION)(env, array, 0, len as i32, ptr);
        }
        jd_free(ptr, len);
        array
    }
}

/// [`crate::jd_protocol`] dla JNI.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_ashkanpotasu_jadeite_JniCalls_protocol(_env: Env, _class: Object) -> i32 {
    crate::PROTOCOL as i32
}
