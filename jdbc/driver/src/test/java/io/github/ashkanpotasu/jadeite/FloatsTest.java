package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledForJreRange;
import org.junit.jupiter.api.condition.JRE;

class FloatsTest {
    @Test
    void knownMistakesOfOldJava() {
        assertEquals("7.942E21", Floats.text(7.942e21));
        assertEquals("2.0E-323", Floats.text(2e-323));
        assertEquals("4.9E-324", Floats.text(Double.MIN_VALUE));
        assertEquals("2.2E-322", Floats.text(2.2e-322));
        assertEquals("2.0E23", Floats.text(2e23));
        assertEquals("-1.0E23", Floats.text(-1e23));
        assertEquals("0.001", Floats.text(0.001));
        assertEquals("9999999.0", Floats.text(9999999.0));
        assertEquals("1.0E7", Floats.text(1e7));
        assertEquals("-0.0", Floats.text(-0.0));
        assertEquals("NaN", Floats.text(Double.NaN));
        assertEquals("1.1E10", Floats.text(1.1e10f));
        assertEquals("1.4E-45", Floats.text(Float.MIN_VALUE));
    }

    /** Wzorcem jest poprawiony {@code toString} nowej Javy. */
    @Test
    @EnabledForJreRange(min = JRE.JAVA_19)
    void digitsAreTheSameAsInNewJava() {
        long x = 0x9E3779B97F4A7C15L;
        for (int i = 0; i < 200_000; i++) {
            x ^= x << 13;
            x ^= x >>> 7;
            x ^= x << 17;
            double any = Double.longBitsToDouble(x);
            double human = (x % 100_000) * Math.pow(10, (int) ((x >>> 40) % 40) - 20);
            double power = Math.scalb(1.0, (int) ((x >>> 20) % 2098) - 1074);
            for (double d : new double[] {any, human, power}) {
                assertEquals(Double.toString(d), Floats.shortest(d), () -> Long.toHexString(Double.doubleToRawLongBits(d)));
            }
            float f = Float.intBitsToFloat((int) x);
            for (float y : new float[] {f, (float) human, Math.scalb(1f, (int) ((x >>> 20) % 277) - 149)}) {
                assertEquals(Float.toString(y), Floats.shortest(y), () -> Integer.toHexString(Float.floatToRawIntBits(y)));
            }
        }
    }
}
