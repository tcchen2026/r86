set base [pwd]
create_project -name project -dir [pwd] -pn GW2AR-LV18QN88C8/I7 -device_version C
set_option -top_module top
set_option -verilog_std v2001
set_option -gen_text_timing_rpt 1
set_option -global_freq 60
set_option -output_base_name nano
foreach src {top.v video.v tmds.v serializer.v memory.v disk.v sdram.v link.v uart.v r86_system.v r86_ram.v nano.cst nano.sdc} { add_file [file join $base $src] }
set_option -replicate_resources 1
set_option -gen_posp 1
set_option -ireg_in_iob 1
set_option -oreg_in_iob 1
set_option -ioreg_in_iob 1
set_option -place_option 2
set_option -route_option 2
set_option -maxfan 64
run all
