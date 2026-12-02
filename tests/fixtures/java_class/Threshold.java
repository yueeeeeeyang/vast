package fixture;

import java.util.function.IntPredicate;

public final class Threshold {
    public static IntPredicate atLeast(int minimum) {
        return value -> value >= minimum;
    }

    public static final class Label {
        public String text() {
            return "合格";
        }
    }
}
