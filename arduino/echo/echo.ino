// Reads lines off the serial port and says them back, to exercise the USART's
// receiving half: `Serial.available()` and `Serial.read()` are fed by the
// USART_RX interrupt, so this only prints anything if the emulated receiver
// raises RX Complete with the byte in UDR.

void setup() {
    Serial.begin(9600);
    Serial.println("ready");
}

void loop() {
    if (Serial.available()) {
        String line = Serial.readStringUntil('\n');
        Serial.print("echo: ");
        Serial.println(line);
    }
}
