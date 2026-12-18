package io.github.ashkanpotasu.jadeite;

/**
 * Biblioteka natywna wołana przez JNI ({@code ffi/src/jni.rs}) – dla Javy 17–21.
 *
 * <p>Nazwa klasy, pakietu i obu metod natywnych jest częścią nazw funkcji w bibliotece, więc zmiana wymaga poprawki także tam.
 */
final class JniCalls extends NativeCalls {
    static {
        System.load(NativeLibrary.FILE.toAbsolutePath().toString());
    }

    @Override
    int version() {
        return protocol();
    }

    @Override
    byte[] invoke(int function, long handle, byte[] first, byte[] second, int a, int b, long c, long d) {
        return call(function, handle, first, first.length, second, second.length, a, b, c, d);
    }

    private static native int protocol();

    private static native byte[] call(int function, long handle, byte[] first, int firstLength, byte[] second, int secondLength,
            int a, int b, long c, long d);
}
