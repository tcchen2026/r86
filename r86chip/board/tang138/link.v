// Half-duplex command link. A request is visible only after a correct CRC.
// The CPU may read a sector from the receive buffer while the host polls.
module tang_link #(parameter integer MHZ = 50, parameter integer BUFFER_BITS = 10)(
    input clk, input reset, input rx, output tx,
    output reg [7:0] op, output reg [31:0] arg, output reg [31:0] count,
    output request, input finish, input [7:0] result,
    input [511:0] status,
    input wake, input locked, input [9:0] read_index, output [31:0] read_word,
    input put, input [6:0] put_index, input [31:0] put_word
);
    wire [7:0] raw;
    wire received,ready;
    reg [7:0] send;
    localparam MAGIC=0, NEXT=1, BODY=2, LOW=3, HIGH=4, COMMAND=5, REPLY=6;
    reg [2:0] state;
    tang_uart #(.MHZ(MHZ)) serial(clk,reset,rx,tx,raw,received,send,state==REPLY,ready);

    // Keep Ctrl-X out of the BL616 terminal input even for binary sectors.
    reg escaped;
    wire quote = !escaped && raw==8'h7d;
    wire got = received && !quote;
    wire [7:0] data = escaped ? raw ^ 8'h20 : raw;

    function [15:0] crc16(input [15:0] old, input [7:0] octet);
        reg [15:0] c;
        integer k;
        begin
            c = old ^ {octet,8'b0};
            for (k=0; k<8; k=k+1)
                c = (c << 1) ^ (c[15] ? 16'h1021 : 16'b0);
            crc16 = c;
        end
    endfunction

    reg [7:0] token, code, crc_lo;
    reg [15:0] crc;
    reg [12:0] index;
    reg [9:0] length;
    reg [22:0] timeout_count;
    reg [23:0] gather;
    reg blocked;
    wire [12:0] offset = index - 13'd10;
    wire [12:0] reply_offset = index - 13'd4;
    wire payload = op==2 || op==5;
    // Only the monitor accepts a FEED that fits this board's buffer.
    wire [2:0] extra = op==5 ? count[2:0] : 3'd0;
    wire store = got && state==BODY && index>=10 && offset[1:0]==3 && !blocked;
    // A sector reply owns the buffer only with the CPU held or a disk
    // write awaiting acknowledgement. Status and error replies leave the
    // read port with the CPU. Starting a write discards any read-ahead.
    wire sending = state==REPLY && length==512;
    wire [BUFFER_BITS-1:0] rd = sending ? reply_offset[8:2] : read_index[BUFFER_BITS-1:0];
    wire [BUFFER_BITS-1:0] wr = put ? put_index : offset[BUFFER_BITS+1:2];
    r86_blockram #(.ADDR(BUFFER_BITS),.WIDTH(32)) packet (
        clk,rd,read_word,store || put,wr,put ? put_word : {data,gather},!(store || put),);

    reg [511:0] snapshot;
    always @(posedge clk) begin
        if (reset || state==MAGIC || &timeout_count) escaped <= 0;
        else if (received) escaped <= quote;
    end
    assign request = state==COMMAND;
    always @* begin
        case (index)
            0: send = 8'h38;
            1: send = 8'h52;
            2: send = token;
            3: send = code;
            default: begin
                if (reply_offset == length) send = crc[7:0];
                else if (reply_offset > length) send = crc[15:8];
                else if (op==0) send = snapshot[7:0];
                else send = read_word[{reply_offset[1:0],3'b0} +: 8];
            end
        endcase
    end

    always @(posedge clk) begin
        if (reset) begin
            state <= MAGIC;
            timeout_count <= 0;
        end else if (state == COMMAND) begin
            // Bound a host wait even while the CPU runs without disk I/O.
            timeout_count <= timeout_count + 1'b1;
            if (finish && (op!=0 || !count[0] || wake || timeout_count[20])) begin
                code <= result;
                length <= result!=0 ? 0 : op==0 ? 64 : (op==1 || op==6) ? 512 : 0;
                if (op==0) snapshot <= status;
                state <= REPLY;
                index <= 0;
                crc <= 16'hffff;
            end
        end else if (state == REPLY) begin
            if (ready) begin
                if (index>=2 && index<length+4) crc <= crc16(crc,send);
                if (index>=4 && op==0) snapshot <= snapshot >> 8;
                if (index == length+5) state <= MAGIC;
                index <= index+1'b1;
            end
        end else if (got) begin
            timeout_count <= 0;
            case (state)
                MAGIC: if (data==8'h52) state <= NEXT;
                NEXT: begin
                    state <= data==8'h38 ? BODY : data==8'h52 ? NEXT : MAGIC;
                    index <= 0;
                    crc <= 16'hffff;
                    blocked <= 0;
                end
                BODY: begin
                    crc <= crc16(crc,data);
                    index <= index+1'b1;
                    if (index==0) begin
                        op <= data;
                        blocked <= locked && (data==2 || data==5);
                    end
                    if (index==1) token <= data;
                    if (index>=2 && index<6) arg <= {data,arg[31:8]};
                    if (index>=6 && index<10) count <= {data,count[31:8]};
                    gather <= {data,gather[23:8]};
                    if (payload ? offset=={1'b0,extra,9'h1ff} : index==9) state <= LOW;
                end
                LOW: begin crc_lo <= data; state <= HIGH; end
                HIGH: begin
                    if ({data,crc_lo}==crc && !blocked) state <= COMMAND;
                    else begin
                        index <= 0;
                        length <= 0;
                        code <= blocked ? 2 : 1;
                        crc <= 16'hffff;
                        state <= REPLY;
                    end
                end
                default: state <= MAGIC;
            endcase
        end else if (state!=MAGIC) begin
            timeout_count <= timeout_count+1'b1;
            if (&timeout_count) state <= MAGIC;
        end
    end
endmodule
