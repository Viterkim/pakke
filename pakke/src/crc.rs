static TABLES: [[u32; 256]; 8] = tables();

pub fn crc32(bytes: &[u8]) -> u32 {
    let (words, last) = bytes.as_chunks::<8>();
    let sum = words.iter().fold(u32::MAX, |sum, word| {
        let word = u64::from_le_bytes(*word) ^ u64::from(sum);
        let word = word.to_le_bytes().into_iter();
        word.zip(TABLES.iter().rev())
            .fold(0, |sum, (byte, table)| sum ^ table[usize::from(byte)])
    });

    !last.iter().fold(sum, |sum, &byte| {
        sum >> 8 ^ TABLES[0][usize::from(sum as u8 ^ byte)]
    })
}

const fn tables() -> [[u32; 256]; 8] {
    let mut tables = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut sum = byte as u32;
        let mut index = 0;
        while index < 64 {
            sum = sum >> 1 ^ if sum & 1 == 1 { 0xedb8_8320 } else { 0 };
            index += 1;
            if index % 8 == 0 {
                tables[index / 8 - 1][byte] = sum;
            }
        }
        byte += 1;
    }
    tables
}
