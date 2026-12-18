package io.github.ashkanpotasu.jadeite;

import java.lang.foreign.Arena;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.SymbolLookup;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;

/**
 * Biblioteka natywna wołana przez Foreign Function &amp; Memory API – dla Javy 22+. Kompilowana osobno (Java 22)
 * i trafia do {@code META-INF/versions/22}, więc starsza Java jej nie widzi.
 *
 * <p>Bufor odpowiedzi powstaje w Ruście; jest od razu kopiowany na stertę Javy i zwalniany ({@code jd_free}).
 */
@SuppressWarnings("restricted") // ładowanie biblioteki i wywołania natywne – cel tej klasy
final class FfmCalls extends NativeCalls {
    private static final ValueLayout.OfLong U64 = ValueLayout.JAVA_LONG;
    private static final ValueLayout.OfLong SIZE = ValueLayout.JAVA_LONG; // size_t na 64-bitowych systemach
    private static final ValueLayout.OfInt U32 = ValueLayout.JAVA_INT;
    private static final ValueLayout PTR = ValueLayout.ADDRESS;

    // pola statyczne: tylko taki `MethodHandle` JIT traktuje jak stałą i wstawia wywołanie w miejsce
    private static final MethodHandle PROTOCOL;
    private static final MethodHandle CALL;
    private static final MethodHandle FREE;

    static {
        SymbolLookup lib = SymbolLookup.libraryLookup(NativeLibrary.FILE, Arena.global());
        Linker linker = Linker.nativeLinker();
        PROTOCOL = linker.downcallHandle(find(lib, "jd_protocol"), FunctionDescriptor.of(U32));
        CALL = linker.downcallHandle(find(lib, "jd_call"),
                FunctionDescriptor.of(PTR, U32, U64, PTR, SIZE, PTR, SIZE, U32, U32, U64, U64, PTR));
        FREE = linker.downcallHandle(find(lib, "jd_free"), FunctionDescriptor.ofVoid(PTR, SIZE));
    }

    private static MemorySegment find(SymbolLookup lib, String name) {
        return lib.find(name).orElseThrow(() -> new IllegalStateException("missing native function " + name));
    }

    @Override
    int version() {
        try {
            return (int) PROTOCOL.invokeExact();
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    @Override
    byte[] invoke(int function, long handle, byte[] first, byte[] second, int a, int b, long c, long d) {
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment size = arena.allocate(SIZE);
            MemorySegment reply = (MemorySegment) CALL.invokeExact(function, handle, bytes(arena, first), (long) first.length,
                    bytes(arena, second), (long) second.length, a, b, c, d, size);
            long len = size.get(SIZE, 0);
            try {
                return reply.reinterpret(len).toArray(ValueLayout.JAVA_BYTE);
            } finally {
                FREE.invokeExact(reply, len);
            }
        } catch (RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    private static MemorySegment bytes(Arena arena, byte[] b) {
        return b.length == 0 ? MemorySegment.NULL : arena.allocateFrom(ValueLayout.JAVA_BYTE, b);
    }
}
