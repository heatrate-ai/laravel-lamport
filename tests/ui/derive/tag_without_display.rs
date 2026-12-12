#[derive(serde::Serialize, serde::Deserialize)]
struct Seats(u32);

#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
struct SeatsChanged {
    #[tag]
    seats: Seats,
}

fn main() {}
