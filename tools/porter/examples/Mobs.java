import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;

/** A few moving things in a small world, updated tick by tick. */
public class Mobs {
    interface Ticking {
        void tick(World world);

        default boolean isAlive() {
            return true;
        }
    }

    static abstract class Entity implements Ticking {
        private static int nextId = 1;

        final int id = nextId++;
        protected double x, y;
        protected double vx, vy;
        protected int health;

        Entity(double x, double y, int health) {
            this.x = x;
            this.y = y;
            this.health = health;
        }

        abstract String kind();

        @Override
        public void tick(World world) {
            vy -= 0.08;
            vx *= 0.91;
            vy *= 0.98;
            x += vx;
            y += vy;
            if (y < 0) {
                y = 0;
                vy = 0;
                onLand(world);
            }
        }

        protected void onLand(World world) {
        }

        void hurt(int amount) {
            health = Math.max(0, health - amount);
        }

        @Override
        public boolean isAlive() {
            return health > 0;
        }

        double distance(Entity other) {
            double dx = x - other.x, dy = y - other.y;
            return Math.sqrt(dx * dx + dy * dy);
        }

        @Override
        public String toString() {
            return String.format("%s#%d(%.3f, %.3f) %d", kind(), id, x, y, health);
        }
    }

    static class Slime extends Entity {
        private final int size;
        private int jumps;

        Slime(double x, double y, int size) {
            super(x, y, size * 4);
            this.size = size;
        }

        @Override
        String kind() {
            return size > 1 ? "slime" : "tiny slime";
        }

        @Override
        protected void onLand(World world) {
            jumps++;
            vy = 0.42;
            vx += (world.random.nextDouble() - 0.5) * size;
            if (jumps % 3 == 0 && size > 1) {
                world.spawn(new Slime(x, y + 0.5, size - 1));
            }
        }
    }

    static class Arrow extends Entity {
        private final Entity owner;
        private int age;

        Arrow(Entity owner, double vx, double vy) {
            super(owner.x, owner.y + 1, 1);
            this.owner = owner;
            this.vx = vx;
            this.vy = vy;
        }

        @Override
        String kind() {
            return "arrow";
        }

        @Override
        public void tick(World world) {
            super.tick(world);
            Entity hit = world.nearest(this, 0.9);
            if (hit != null) {
                hit.hurt(3 + world.random.nextInt(3));
                world.count("hits");
                health = 0;
            } else if (++age > 30) {
                health = 0;
            }
        }
    }

    static class Archer extends Entity {
        private int wait = 5;

        Archer(double x) {
            super(x, 0, 20);
        }

        @Override
        String kind() {
            return "archer";
        }

        @Override
        public void tick(World world) {
            super.tick(world);
            if (--wait > 0) return;
            Entity target = world.nearest(this, 16);
            if (target == null) return;
            wait = 8;
            double side = target.x < x ? -1 : 1;
            world.spawn(new Arrow(this, side * 0.9, 0.2));
            world.count("shots");
        }
    }

    static class World {
        private final List<Entity> entities = new ArrayList<>();
        private final List<Entity> added = new ArrayList<>();
        private final Map<String, Integer> counts = new HashMap<>();
        final Random random;

        World(long seed) {
            random = new Random(seed);
        }

        void spawn(Entity e) {
            added.add(e);
            count(e.kind());
        }

        void count(String what) {
            counts.merge(what, 1, Integer::sum);
        }

        void tick() {
            for (Entity e : entities) {
                if (e.isAlive()) e.tick(this);
            }
            entities.removeIf(e -> !e.isAlive());
            entities.addAll(added);
            added.clear();
        }

        /** The closest living slime, or null. */
        Entity nearest(Entity from, double max) {
            Entity best = null;
            double bestDistance = max;
            for (Entity e : entities) {
                if (!(e instanceof Slime) || !e.isAlive()) continue;
                double d = from.distance(e);
                if (d < bestDistance) {
                    best = e;
                    bestDistance = d;
                }
            }
            return best;
        }
    }

    public static void main(String[] args) {
        World world = new World(42);
        world.spawn(new Archer(0));
        world.spawn(new Slime(6, 2, 3));
        world.spawn(new Slime(-4, 3, 2));
        for (int t = 1; t <= 200; t++) {
            world.tick();
            if (t % 50 == 0) System.out.println("t=" + t + " " + world.entities);
        }
        List<Entity> sorted = new ArrayList<>(world.entities);
        sorted.sort(Comparator.comparingDouble(e -> e.x));
        for (Entity e : sorted) System.out.print(e.id + " ");
        System.out.println();
        System.out.println(world.counts + " " + Entity.nextId);
        double sum = 0;
        for (Entity e : world.entities) sum += e.x * e.y;
        System.out.println(sum);
    }
}
