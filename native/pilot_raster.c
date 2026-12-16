// Indexed raster for model and stylus operations. No parsing, file access or
// OS input. Every write is clipped to the actual backing store.
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
typedef struct { uint8_t *p; int w,h; uint8_t ink; } Image;
static void span(Image im,int x,int y,int r) {
    if (y<0 || y>=im.h || x>=im.w || r<0 || x>r) return;
    if (x<0) x=0;
    if (r>=im.w) r=im.w-1;
    memset(im.p+y*im.w+x,im.ink,(size_t)(r-x+1));
}
static void segment(Image im,int x,int y,int r,int b,int width){
    int dx=abs(r-x), sx=x<r?1:-1, dy=-abs(b-y), sy=y<b?1:-1;
    int error=dx+dy;
    for(;;) {
        int lo=width/2,hi=width-lo-1;
        for(int j=y-lo;j<=y+hi;j++)span(im,x-lo,j,x+hi);
        if(x==r && y==b)break;
        int e=error*2;
        if(e>=dy){error+=dy;x+=sx;}
        if(e<=dx){error+=dx;y+=sy;}
    }
}
static void ellipse(Image im,int cx,int cy,int a,int b) {
    // A scanline walk with integer edges is stable across CPU architectures.
    int x=a;
    const int64_t aa=(int64_t)a*a,bb=(int64_t)b*b;
    for(int y=0;y<=b;y++){
        while(x>0 && (int64_t)x*x*bb + (int64_t)y*y*aa>aa*bb)x--;
        span(im,cx-x,cy+y,cx+x);
        if(y)span(im,cx-x,cy-y,cx+x);
    }
}
static void polygon(Image im,const int32_t *p,int n){
    for(int y=0;y<im.h;y++){
        int edges[64],k=0;
        for(int i=0,j=n-2;i<n;j=i,i+=2){
            const int x=p[j],a=p[j+1],r=p[i],b=p[i+1];
            if((a<=y && b>y)||(b<=y && a>y)){
                int cross=x+(y-a)*(r-x)/(b-a);
                int pos=k++;
                while(pos && edges[pos-1]>cross){edges[pos]=edges[pos-1];pos--;}
                edges[pos]=cross;
            }
        }
        for(int j=1;j<k;j+=2)span(im,edges[j-1],y,edges[j]);
    }
}
int pilot_raster(uint8_t *dest,size_t bytes,int w,int h,uint8_t ink,int kind,
                 const int32_t *coords,int n,int width) {
    if(!dest || !coords || w<1 || w>256 || h<1 || h>192 || (size_t)w*h!=bytes ||
       n<(kind==7 ? 2 : 4) || n>128 || n%2 || width<1 || width>12) return 0;
    for(int i=0;i<n;i++)if(coords[i]<-512 || coords[i]>512)return 0;
    Image im={dest,w,h,ink};
    // Validate an entire group before touching any pixels. The short
    // forms batch same-ink geometry without joining disjoint shapes.
    if(kind==7){
        for(int i=0;i<n;i+=2)span(im,coords[i],coords[i+1],coords[i]);
    }else if((kind==1 && n==4) || (kind==5 && n%4==0)){
        for(int i=0;i<n;i+=4){
            int x=coords[i],y=coords[i+1],u=coords[i+2],v=coords[i+3];
            int l=x<u?x:u,r=x>u?x:u;
            for(int j=(y<v?y:v);j<=(y>v?y:v);j++)span(im,l,j,r);
        }
    }else if((kind==2 && n==4) || (kind==6 && n%4==0)){
        for(int i=0;i<n;i+=4)if(coords[i+2]<=0 || coords[i+3]<=0)return 0;
        for(int i=0;i<n;i+=4)
            ellipse(im,coords[i],coords[i+1],coords[i+2],coords[i+3]);
    }else if(kind==3 || (kind==4 && n>=6)){
        if(kind==4)polygon(im,coords,n);
        for(int i=2;i<n;i+=2)segment(im,coords[i-2],coords[i-1],coords[i],coords[i+1],width);
        if(kind==4)segment(im,coords[n-2],coords[n-1],coords[0],coords[1],width);
    }else return 0;
    return 1;
}
