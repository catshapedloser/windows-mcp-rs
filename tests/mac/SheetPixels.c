// Sample the centers of all square cells in an isolated spreadsheet window.
// A match requires both the true shape and the true colors, independent of
// Excel's own AX selection, title, and the .xlsx verification inside Pilot.
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <time.h>

typedef struct { uint8_t r,g,b; } RGB;
static RGB *read_rgb(const char *path,size_t count) {
    FILE *f=fopen(path,"rb");
    RGB *p=calloc(count,sizeof(*p));
    if (!f || !p || fread(p,sizeof(*p),count,f)!=count || fgetc(f)!=EOF) exit(65);
    fclose(f);
    return p;
}
static inline int diff(RGB a,RGB b) {
    int r=abs((int)a.r-b.r),g=abs((int)a.g-b.g),bl=abs((int)a.b-b.b);
    int m=r>g?r:g;
    return m>bl?m:bl;
}
int main(int argc,char **argv){
    if(argc!=7) return 64;
    int w=atoi(argv[1]),h=atoi(argv[2]),cols=atoi(argv[3]),rows=atoi(argv[4]);
    if(w<1 || h<1 || cols<10 || rows<10 || cols>256 || rows>256 || w>8192 || h>8192) return 64;
    RGB *frame=read_rgb(argv[5],(size_t)w*h), *ref=read_rgb(argv[6],(size_t)cols*rows);
    struct timespec a,b;clock_gettime(CLOCK_MONOTONIC,&a);
    int score=-1,cx=0,cy=0,stride=0;
    for (int step=2;step<=20 && step*cols<=w && step*rows<=h;step++){
        for(int y=step/2;y<=h-step*rows+step/2;y++){
            for(int x=step/2;x<=w-step*cols+step/2;x++){
                if(diff(frame[(y+step*3)*w+x+step*7],ref[3*cols+7])>14) continue;
                int n=0;
                for(int j=3;j<rows;j+=9) for(int i=5;i<cols;i+=11){
                    n+=diff(frame[(y+step*j)*w+x+step*i],ref[j*cols+i])<=14;
                }
                if(n>score){
                    score=n;cx=x;cy=y;stride=step;
                }
            }
        }
    }
    if(stride==0) return 2;
    // Sparse probes can alias within a single tile. The outer edges and
    // middle of each cell resolve alignment without fitting non-square cells.
    int best=-1,xx=cx,yy=cy;
    for(int y=cy-stride+1;y<cy+stride;y++) for(int x=cx-stride+1;x<cx+stride;x++){
        if(x<stride/2 || y<stride/2 || x>w-stride*cols+stride/2 || y>h-stride*rows+stride/2)continue;
        int n=0;
        for(int j=0;j<rows;j++)for(int i=0;i<cols;i++){
            int pos=(y+j*stride)*w+x+i*stride;
            RGB target=ref[j*cols+i];
            n+=8*(diff(frame[pos],target)<=14);
            if(stride>=3){
                n+=diff(frame[pos-w],target)<=14;n+=diff(frame[pos+w],target)<=14;
                n+=diff(frame[pos-1],target)<=14;n+=diff(frame[pos+1],target)<=14;
            }
        }
        if(n>best){best=n;xx=x;yy=y;}
    }
    cx=xx;cy=yy;
    int ok=0,exact=0,maximum=0;
    for(int j=0;j<rows;j++) for(int i=0;i<cols;i++){
        int d=diff(frame[(cy+stride*j)*w+cx+stride*i],ref[j*cols+i]);
        ok+=d<=14;exact+=d==0;if(d>maximum)maximum=d;
    }
    clock_gettime(CLOCK_MONOTONIC,&b);
    long us=(b.tv_sec-a.tv_sec)*1000000L+(b.tv_nsec-a.tv_nsec)/1000;
    printf("{\"cells\":%d,\"matched\":%d,\"exact\":%d,\"max_channel_error\":%d,\"step\":%d,\"first_center\":[%d,%d],\"time_us\":%ld}\n",cols*rows,ok,exact,maximum,stride,cx,cy,us);
    free(frame);free(ref);
    return ok==rows*cols?0:1;
}
