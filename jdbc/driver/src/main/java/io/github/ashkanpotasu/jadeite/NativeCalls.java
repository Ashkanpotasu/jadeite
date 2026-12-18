package io.github.ashkanpotasu.jadeite;

/** Jedna z dwóch dróg do biblioteki natywnej (patrz {@link Native}). */
abstract class NativeCalls {
    /** Wersja protokołu biblioteki ({@code jd_protocol}). */
    abstract int version();

    /**
     * {@code jd_call}: znaczenie argumentów zależy od funkcji, niepotrzebne są puste lub zerowe.
     *
     * @return cała odpowiedź razem z bajtem statusu
     */
    abstract byte[] invoke(int function, long handle, byte[] first, byte[] second, int a, int b, long c, long d);
}
