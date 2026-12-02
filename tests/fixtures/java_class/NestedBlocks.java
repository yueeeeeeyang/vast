package fixture;

public final class NestedBlocks {
    public static Runnable anonymous() {
        return new Runnable() {
            public void run() {
                int count = 3;
                while (count > 0) {
                    if (count == 1) {
                        System.out.println("}");
                    } else {
                        System.out.println("{");
                    }
                    count--;
                }
            }
        };
    }

    public static Runnable local() {
        class LocalTask implements Runnable {
            public void run() {
                System.out.println("local");
            }
        }
        return new LocalTask();
    }

    static {
        System.out.println("ready");
    }

    public static final class Holder {
        public static final Runnable TASK = new Runnable() {
            public void run() {
                System.out.println("field");
            }
        };
    }
}
