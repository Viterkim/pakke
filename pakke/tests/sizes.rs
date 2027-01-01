#![cfg(feature = "macros")]
use pakke::{Encode, MessageMax, Pak, PakError, PakReason, Sink, Writer};

#[derive(Pak, Clone, Default)]
struct User {
    id: u32,
    kind: u8,
    score: u64,
    on: bool,
    friends: Vec<u32>,
    note: String,
}

#[derive(Pak)]
struct Badge {
    id: [u8; 16],
    name: String,
    color: u32,
}

#[derive(Pak)]
struct Person {
    id: u64,
    name: String,
    muted: bool,
    badges: Vec<Badge>,
}

#[derive(Pak)]
struct Room {
    id: [u8; 16],
    name: String,
    open: bool,
    limit: u16,
    people: Vec<Person>,
}

#[derive(Pak)]
struct Group {
    name: String,
    rooms: Vec<Room>,
}

#[derive(Pak)]
struct Pane {
    size: f32,
    name: String,
    open: bool,
    focus: bool,
    kids: Vec<Pane>,
}

#[derive(Pak)]
enum Change {
    Joined { id: u16, name: String },
    Left(u16),
    Say { from: u64, text: String },
    Many(Vec<u64>),
}

struct Limited<'a, T>(&'a T, usize);
impl<T: Encode> Encode for Limited<'_, T> {
    type Bytes = Vec<u8>;

    fn message_max(&self) -> MessageMax {
        MessageMax {
            bytes: self.1,
            ..MessageMax::NONE
        }
    }

    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.0.put_in(sink)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.write(self.0)
    }
}

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }

    fn name(&mut self) -> String {
        let length = 3 + self.roll(11);
        self.text(length)
    }

    fn text(&mut self, length: u64) -> String {
        let letters = (0..length).map(|_| char::from(b'a' + self.roll(26) as u8));
        letters.collect()
    }

    fn id(&mut self) -> [u8; 16] {
        std::array::from_fn(|_| self.roll(256) as u8)
    }
}

fn users(count: u32, odd: Option<usize>, friends: u32, note: usize) -> Vec<User> {
    let user = |index: u32| User {
        id: 100_000 + index,
        kind: 1,
        score: 5000 + u64::from(index) % 50,
        on: true,
        friends: if index.is_multiple_of(9) {
            vec![index]
        } else {
            Vec::new()
        },
        note: String::new(),
    };
    let mut users: Vec<_> = (0..count).map(user).collect();
    if let Some(odd) = odd {
        users[odd].friends = (0..friends).map(|friend| friend * 7 + 90_000).collect();
        users[odd].note = "x".repeat(note);
    }
    users
}

fn groups(groups: u64, rooms: u64, people: u64, badges: u64) -> Vec<Group> {
    let mut dice = Dice(85);
    let dice = &mut dice;
    let mut all = Vec::new();
    for _ in 0..groups {
        let mut group = Group {
            name: dice.name(),
            rooms: Vec::new(),
        };
        for _ in 0..rooms {
            let mut room = Room {
                id: dice.id(),
                name: dice.name(),
                open: true,
                limit: 0,
                people: Vec::new(),
            };
            for _ in 0..people {
                room.people.push(Person {
                    id: dice.roll(5000),
                    name: dice.name(),
                    muted: dice.roll(3) == 0,
                    badges: Vec::new(),
                });
                let person = room.people.last_mut();
                let badge = |_| Badge {
                    id: dice.id(),
                    name: dice.name(),
                    color: dice.roll(1 << 24) as u32,
                };
                person.unwrap().badges = (0..badges).map(badge).collect();
            }
            group.rooms.push(room);
        }
        all.push(group);
    }
    all
}

fn pane(dice: &mut Dice, deep: u32, wide: u32) -> Pane {
    let kids = if deep == 0 { 0 } else { wide };
    Pane {
        size: 0.5,
        name: dice.name(),
        open: true,
        focus: false,
        kids: (0..kids).map(|_| pane(dice, deep - 1, wide)).collect(),
    }
}

fn numbers(count: u64, odd: u64) -> Vec<u64> {
    let number = |index| match index % odd {
        7 => u64::MAX - index,
        _ => index % 60,
    };
    (0..count).map(number).collect()
}

// The original encoded sizes are from 0.0.3. For a new case, record the current size.
#[test]
fn sizes() {
    let mut dice = Dice(85);
    let dice = &mut dice;
    let mut worse = String::new();
    macro_rules! sizes {
        ($($name:literal, $list:expr, $before:literal;)*) => { $({
            let list = $list;
            let size = pakke::encoded_len(&list).unwrap();
            assert_eq!(pakke::encode(&Limited(&list, size)).unwrap().len(), size);
            let error = pakke::encode(&Limited(&list, size - 1)).unwrap_err();
            assert!(matches!(error.0.reason, PakReason::MessageTooLong { .. }));
            println!("{} {size}", $name);
            if size > $before + 4 {
                worse += &format!("{}: {} to {size}\n", $name, $before);
            }
        })* };
    }

    sizes! {
        "1,000 users", users(1000, None, 0, 0), 884;
        "first user has 300 friends", users(10_000, Some(0), 300, 0), 10_340;
        "middle user has 300 friends", users(10_000, Some(5000), 300, 0), 10_341;
        "last user has 300 friends", users(10_000, Some(9999), 300, 0), 9767;
        "first user has a long note", users(10_000, Some(0), 0, 4000), 12_684;
        "middle user has a long note", users(10_000, Some(5000), 0, 4000), 12_687;
        "20 users", users(20, Some(3), 9, 20), 231;
        "40 users", users(40, Some(0), 300, 4000), 4768;

        "numbers", (0..1000).map(|_| dice.roll(90_000) as u32).collect::<Vec<_>>(), 2128;
        "one large u64 every 3,000 values", numbers(20_000, 3000), 40_008;
        "one large u64 every 100 values", numbers(20_000, 100), 40_008;
        "one large u64 every 9 values", numbers(20_000, 9), 40_008;
        "times", (0..1000).map(|x| 1_700_000_000_000 + x * 1000 + dice.roll(5000)).collect::<Vec<_>>(), 1761;
        "bools", (0..1000).map(|_| dice.roll(2) == 0).collect::<Vec<_>>(), 128;
        "options", (0..1000).map(|x| (x % 3 > 0).then_some(x)).collect::<Vec<Option<u32>>>(), 215;
        "4,097 colors", (0..4097).map(|_| [(); 3].map(|()| dice.roll(256) as u8)).map(|[r, g, b]| (r, g, b)).collect::<Vec<_>>(), 12_299;
        "4,097 sizes", (0..4097).map(|_| (dice.roll(65_536) as u16, dice.roll(65_536) as u16)).collect::<Vec<_>>(), 16_394;
        "8,193 sizes", (0..8193).map(|_| (dice.roll(65_536) as u16, dice.roll(65_536) as u16)).collect::<Vec<_>>(), 32_781;
        "8,193 ids", (0..8193).map(|x| (x, dice.roll(1 << 40), true)).collect::<Vec<(u32, u64, bool)>>(), 40_987;

        "names", (0..100).map(|_| dice.name()).collect::<Vec<_>>(), 793;
        "notes", (0..40).map(|x| User { id: x, note: dice.text(3000), ..User::default() }).collect::<Vec<_>>(), 120_281;
        "lists of consecutive numbers", (0..40).map(|x| (x * 77..x * 77 + 200).collect()).collect::<Vec<Vec<u32>>>(), 7008;
        "lists with step sizes from 1 to 9", (0..40).map(|x| (0..200).map(|i| x * 7919 % 100_000 + i * (x % 9 + 1)).collect()).collect::<Vec<Vec<u32>>>(), 17_005;
        "lists of numbers", (0..40).map(|_| (0..200).map(|_| dice.roll(5000) as u32).collect()).collect::<Vec<Vec<_>>>(), 13_005;
        "long lists of numbers", (0..40).map(|_| (0..1000).map(|_| dice.roll(5000) as u32).collect()).collect::<Vec<Vec<_>>>(), 65_121;
        "changes", (0..200).map(|_| match dice.roll(4) {
            0 => Change::Joined { id: dice.roll(900) as u16, name: dice.name() },
            1 => Change::Left(dice.roll(900) as u16),
            2 => Change::Say { from: dice.roll(1 << 33), text: dice.text(40) },
            _ => Change::Many((0..dice.roll(9)).map(|_| dice.roll(5000)).collect()),
        }).collect::<Vec<_>>(), 3358;

        "a room", groups(1, 1, 10, 2), 729;
        "5 rooms", groups(1, 5, 3, 1), 761;
        "groups", groups(4, 10, 20, 2), 57_748;
        "large groups", groups(10, 10, 40, 2), 265_021;
        "panes", pane(dice, 5, 4), 21_827;
        "a deep pane", pane(dice, 40, 1), 646;
    }
    assert!(worse.is_empty(), "encoded size increased by more than 4 bytes\n{worse}");
}
